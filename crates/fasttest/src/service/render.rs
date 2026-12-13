//! JSON envelope rendering through the exact-byte budget
//! (ADR-015): the summary never exceeds `summary_max_bytes`, with
//! counts conserved (`shown + truncated == totals`).

use std::path::{Path, PathBuf};

use fasttest_core::{
    BudgetGroupInput, Snippet, Truncated, apply_budget, confine_path, extract_snippet,
};
use fasttest_store::format_group_ref;

use crate::service::{ReadResult, RunOutcome, ServiceError};

/// Redact then sanitize one derived string (ADR-012 T3 + ADR-022
/// T5): every string reaching a summary/detail surface goes
/// through both, in this order, before budgeting.
fn derived_text(text: &str, secrets: &[String], patterns: &[&str]) -> String {
    fasttest_core::sanitize(&fasttest_core::redact_text(text, secrets, patterns))
}

/// Snippet for a site, confined to `root` (T4). Used by the run
/// path (stored into the group record) and `detail`. Both root and
/// candidate are canonicalized first (missing file -> no snippet),
/// so a root-internal symlink to outside the root resolves outside
/// and is refused by `confine_path`.
pub(crate) struct SnippetCache {
    canon_root: Option<PathBuf>,
    files: std::collections::HashMap<String, Option<Vec<u8>>>,
}

impl SnippetCache {
    pub(crate) fn new(root: &Path) -> Self {
        Self {
            canon_root: std::fs::canonicalize(root).ok(),
            files: std::collections::HashMap::new(),
        }
    }

    pub(crate) fn snippet_for_site(
        &mut self,
        root: &Path,
        file: &str,
        line: u32,
    ) -> Option<Snippet> {
        if file.is_empty() || line == 0 {
            return None;
        }
        extract_snippet(self.load(root, file)?, line).ok()
    }

    /// The whole file, confined to `root` (T4), cached.
    fn load(&mut self, root: &Path, file: &str) -> Option<&Vec<u8>> {
        let canon_root = self.canon_root.as_ref()?;
        let bytes = if self.files.contains_key(file) {
            self.files.get(file)?.as_ref()?
        } else {
            let joined: PathBuf = if Path::new(file).is_absolute() {
                PathBuf::from(file)
            } else {
                root.join(file)
            };
            let loaded = std::fs::canonicalize(&joined)
                .ok()
                .and_then(|canon_cand| confine_path(canon_root, &canon_cand).ok())
                .and_then(|confined| std::fs::read(confined).ok());
            self.files.insert(file.to_owned(), loaded);
            self.files.get(file).and_then(|v| v.as_ref())?
        };
        Some(bytes)
    }
}

pub(crate) fn snippet_for_site(root: &Path, file: &str, line: u32) -> Option<Snippet> {
    if file.is_empty() || line == 0 {
        return None;
    }
    let joined: PathBuf = if Path::new(file).is_absolute() {
        PathBuf::from(file)
    } else {
        root.join(file)
    };
    let canon_root = std::fs::canonicalize(root).ok()?;
    let canon_candidate = std::fs::canonicalize(&joined).ok()?;
    let confined = confine_path(&canon_root, &canon_candidate).ok()?;
    let bytes = std::fs::read(confined).ok()?;
    extract_snippet(&bytes, line).ok()
}

pub(crate) fn test_label(test: &fasttest_core::TestId) -> String {
    let mut s = String::new();
    for part in &test.suite {
        s.push_str(part);
        s.push_str("::");
    }
    s.push_str(&test.name);
    if !test.params.is_empty() {
        s.push_str(&format!("[{}]", test.params));
    }
    s
}

fn group_inputs(
    outcome: &RunOutcome,
    root: &Path,
    secrets: &[String],
    patterns: &[&str],
) -> Vec<BudgetGroupInput> {
    let mut cache = SnippetCache::new(root);
    outcome
        .groups
        .iter()
        .map(|g| {
            let rep = &g.group.representative;
            let mut tests = Vec::new();
            for occ in &g.occurrences {
                if let Some(t) = &occ.test {
                    tests.push(derived_text(&test_label(t), secrets, patterns));
                }
            }
            let snippet = rep
                .site
                .as_ref()
                .and_then(|site| cache.snippet_for_site(root, &site.file, site.line))
                .map(|mut s| {
                    for line in &mut s.lines {
                        *line = derived_text(line, secrets, patterns);
                    }
                    s
                });
            BudgetGroupInput {
                reference: format_group_ref(&outcome.run_id, g.group.fp_strict.as_str()),
                origin: rep.origin,
                kind: rep.kind,
                error_type: rep
                    .error_type
                    .as_ref()
                    .map(|e| derived_text(e, secrets, patterns)),
                count: g.group.count,
                is_new: g.is_new,
                is_flaky: g.is_flaky,
                is_regression: g.is_regression,
                message: derived_text(&rep.message, secrets, patterns),
                site: rep
                    .site
                    .as_ref()
                    .map(|s| derived_text(&format!("{}:{}", s.file, s.line), secrets, patterns)),
                tests,
                snippet,
                cluster_id: fasttest_core::cluster_id(&g.group.cluster),
                cluster_size: g.group.cluster_size,
            }
        })
        .collect()
}

/// Maximum number of abandoned run ids included inline in a
/// `store_recovered` warning object (CONTRACTS §2 / ADR-028).
/// The warning always reports the exact `count`, a bounded first-N
/// sample in `ids`, and `truncated` when ids were omitted, so the
/// warning stays small even after mass supervisor death.
pub(crate) const STORE_RECOVERED_MAX_IDS: usize = 5;

/// Warning codes as CONTRACTS §2 objects (`{"code": ...}`). A
/// `store_recovered` warning additionally carries the exact `count`
/// of runs recovery marked `abandoned`, a bounded first-N sample in
/// `ids` (at most `max_recovered_ids`), and `truncated` (the number
/// of omitted ids) whenever `recovered.len() > ids.len()`
/// (VAL-STORE-003, ADR-028). Every other code stays `{"code": ...}`.
pub(crate) fn warning_objects_bounded(
    warnings: &[String],
    recovered: &[fasttest_core::RunId],
    max_recovered_ids: usize,
) -> Vec<serde_json::Value> {
    warnings
        .iter()
        .map(|w| {
            if w == "store_recovered" && !recovered.is_empty() {
                let count = recovered.len();
                let shown = count.min(max_recovered_ids);
                let ids: Vec<&str> = recovered[..shown].iter().map(|id| id.as_str()).collect();
                let truncated = count - shown;
                if truncated > 0 {
                    serde_json::json!({
                        "code": w,
                        "count": count,
                        "ids": ids,
                        "truncated": truncated,
                    })
                } else {
                    serde_json::json!({
                        "code": w,
                        "count": count,
                        "ids": ids,
                    })
                }
            } else {
                serde_json::json!({"code": w})
            }
        })
        .collect()
}

/// Default-capped warning objects (used by read/admin envelopes such
/// as `gc` and `trust`, and as the starting cap for `render_json`).
pub(crate) fn warning_objects(
    warnings: &[String],
    recovered: &[fasttest_core::RunId],
) -> Vec<serde_json::Value> {
    warning_objects_bounded(warnings, recovered, STORE_RECOVERED_MAX_IDS)
}

/// `data.raw.limit` payload for a run the supervisor's output cap
/// ended (VAL-EXEC-008). `reason` and `cap_bytes` say what fired and
/// at what size; `overshoot_bytes` is the recorded overrun;
/// `truncated` means the raw files were cut back to the cap, so the
/// retained artifact is bounded; `after_exit` means only the
/// post-exit combined-size check caught it (a fast writer that
/// outran the 250 ms size poll).
fn raw_limit_value(outcome: &RunOutcome) -> Option<serde_json::Value> {
    let limit = outcome.raw_limit.as_ref()?;
    Some(serde_json::json!({
        "reason": limit.reason,
        "cap_bytes": limit.cap_bytes,
        "overshoot_bytes": limit.overshoot_bytes,
        "truncated": limit.truncated,
        "after_exit": limit.after_exit,
    }))
}

fn value<T: serde::Serialize>(v: &T) -> serde_json::Value {
    serde_json::to_value(v).unwrap_or(serde_json::Value::Null)
}

/// Render the CONTRACTS §2 run envelope as JSON text (≤ budget).
/// Derived strings are redacted with `secrets`/`patterns` (T3)
/// and sanitized (ADR-022) before budgeting, so the byte cap
/// measures what is printed.
pub fn render_json(
    outcome: &RunOutcome,
    root: &Path,
    summary_max: usize,
    command: &str,
    secrets: &[String],
    patterns: &[&str],
) -> String {
    let inputs = group_inputs(outcome, root, secrets, patterns);
    let groups_total = inputs.len();
    let status = &outcome.status;
    let verdict = value(&status.verdict());
    let framework = value(&outcome.framework);
    let invocation = value(&outcome.invocation);
    let evidence = value(&outcome.result.min_evidence);
    let totals = &outcome.result.totals;
    let run_id = outcome.run_id.as_str().to_owned();
    let diagnostics_total = outcome.result.diagnostics.len();
    let scope = value(&outcome.scope);
    let total_tests: u64 = inputs.iter().map(|g| g.tests.len() as u64).sum();
    let all_truncated = Truncated {
        groups: groups_total as u64,
        tests: total_tests,
    };

    let build_envelope = |warnings: &[serde_json::Value],
                          groups: &[fasttest_core::SummaryGroupView],
                          truncated: &Truncated|
     -> Vec<u8> {
        let groups_v: Vec<serde_json::Value> = groups.iter().map(value).collect();
        let env = serde_json::json!({
            "schema_version": fasttest_core::SCHEMA_VERSION,
            "command": command,
            "run_id": run_id,
            "status": {
                "phase": "done",
                "verdict": verdict,
                "scope": scope,
                "verified": status.verified(),
                "exit_code": status.exit_code(),
            },
            "data": {
                "framework": framework,
                "invocation": invocation,
                "duration_ms": outcome.duration_ms,
                "tree_hash": outcome.tree_hash,
                "totals": {
                    "passed": totals.passed, "failed": totals.failed,
                    "errored": totals.errored, "skipped": totals.skipped,
                    "flaky": totals.flaky, "xfailed": totals.xfailed, "xpassed": totals.xpassed,
                    "timeout": totals.timeout, "not_run": totals.not_run,
                },
                "diagnostics_total": diagnostics_total,
                "evidence": evidence,
                "groups_total": groups_total,
                "groups_shown": groups.len(),
                "groups": groups_v,
                "truncated": {"groups": truncated.groups, "tests": truncated.tests},
                "raw": {
                    "stdout_bytes": outcome.stdout_bytes,
                    "stderr_bytes": outcome.stderr_bytes,
                    "retained": true,
                },
            },
            "warnings": warnings,
            "next": [
                {"command": "failures", "args": {"run_id": run_id}},
                {"command": "verify", "args": {}},
            ],
        });
        let mut env = env;
        if let Some(limit) = raw_limit_value(outcome) {
            // VAL-EXEC-008: the cap detail is observable on the
            // envelope, so "overshoot recorded" is verifiable
            // instead of living only on `ExecOutcome` (additive;
            // omitted entirely for runs that ended on their own).
            env["data"]["raw"]["limit"] = limit;
        }
        if !outcome.strategy_phases.is_empty() {
            // --strategy failed-first phase records (P6): the
            // final phase's envelope carries the whole chain.
            env["data"]["strategy"] = serde_json::json!({
                "phases": outcome.strategy_phases,
            });
        }
        serde_json::to_vec(&env).unwrap_or_default()
    };

    // Include `store_recovered` in the budget measurement: start from
    // the bounded sample cap (STORE_RECOVERED_MAX_IDS) and shrink down
    // to 0 inline sample ids if needed so the reserved envelope stays
    // within `summary_max` and L0..L2 group budgeting runs normally
    // without ever dropping `data.totals`.
    let has_recovered = !outcome.recovered_runs.is_empty()
        && outcome.warnings.iter().any(|w| w == "store_recovered");
    let mut cap = if has_recovered {
        outcome.recovered_runs.len().min(STORE_RECOVERED_MAX_IDS)
    } else {
        0
    };
    let mut warnings = warning_objects_bounded(&outcome.warnings, &outcome.recovered_runs, cap);
    if has_recovered {
        while cap > 0 && build_envelope(&warnings, &[], &all_truncated).len() > summary_max {
            cap -= 1;
            warnings = warning_objects_bounded(&outcome.warnings, &outcome.recovered_runs, cap);
        }
    }

    let mut build = |groups: &[fasttest_core::SummaryGroupView],
                     truncated: &Truncated|
     -> Vec<u8> { build_envelope(&warnings, groups, truncated) };

    match apply_budget(inputs, summary_max, &mut build) {
        Ok(budgeted) => {
            // Re-render with the budgeted views: identical bytes to
            // the measurement closure's final call (same inputs).
            let bytes = build(&budgeted.groups, &budgeted.truncated);
            debug_assert!(bytes.len() <= summary_max);
            String::from_utf8_lossy(&bytes).into_owned()
        }
        Err(_) => render_minimal(outcome, command, summary_max, all_truncated),
    }
}

fn render_minimal(
    outcome: &RunOutcome,
    command: &str,
    summary_max: usize,
    truncated: Truncated,
) -> String {
    let status = &outcome.status;
    let totals = &outcome.result.totals;
    let mut env = serde_json::json!({
        "schema_version": fasttest_core::SCHEMA_VERSION,
        "command": command,
        "run_id": outcome.run_id.as_str(),
        "status": {
            "phase": "done",
            "verdict": value(&status.verdict()),
            "scope": value(&outcome.scope),
            "verified": status.verified(),
            "exit_code": status.exit_code(),
        },
        "data": {
            "framework": value(&outcome.framework),
            "invocation": value(&outcome.invocation),
            "duration_ms": outcome.duration_ms,
            "tree_hash": outcome.tree_hash,
            "totals": {
                "passed": totals.passed, "failed": totals.failed,
                "errored": totals.errored, "skipped": totals.skipped,
                "flaky": totals.flaky, "xfailed": totals.xfailed, "xpassed": totals.xpassed,
                "timeout": totals.timeout, "not_run": totals.not_run,
            },
            "diagnostics_total": outcome.result.diagnostics.len(),
            "evidence": value(&outcome.result.min_evidence),
            "groups_total": outcome.groups.len(),
            "groups_shown": 0,
            "groups": [],
            "truncated": {"groups": truncated.groups, "tests": truncated.tests},
            "raw": {"stdout_bytes": outcome.stdout_bytes, "stderr_bytes": outcome.stderr_bytes, "retained": true},
        },
        "warnings": warning_objects_bounded(&outcome.warnings, &outcome.recovered_runs, 0),
        "next": [{"command": "failures", "args": {"run_id": outcome.run_id.as_str()}}],
    });
    if let Some(limit) = raw_limit_value(outcome) {
        env["data"]["raw"]["limit"] = limit;
    }
    if !outcome.strategy_phases.is_empty() {
        env["data"]["strategy"] = serde_json::json!({
            "phases": outcome.strategy_phases,
        });
    }

    // Progressively shed secondary fields if the minimal envelope still
    // exceeds `summary_max`; `data.totals` and `status` are never dropped.
    let mut serialized = serde_json::to_string(&env).unwrap_or_default();
    if serialized.len() > summary_max
        && let Some(data) = env
            .get_mut("data")
            .and_then(serde_json::Value::as_object_mut)
    {
        data.remove("strategy");
        serialized = serde_json::to_string(&env).unwrap_or_default();
    }
    if serialized.len() > summary_max
        && let Some(data) = env
            .get_mut("data")
            .and_then(serde_json::Value::as_object_mut)
    {
        data.remove("tree_hash");
        data.remove("invocation");
        data.remove("evidence");
        serialized = serde_json::to_string(&env).unwrap_or_default();
    }
    if serialized.len() > summary_max {
        if let Some(scope_obj) = env["status"]
            .get_mut("scope")
            .and_then(serde_json::Value::as_object_mut)
        {
            scope_obj.remove("reasons");
        }
        serialized = serde_json::to_string(&env).unwrap_or_default();
    }
    if serialized.len() > summary_max {
        let mut codes_only: Vec<serde_json::Value> = outcome
            .warnings
            .iter()
            .map(|w| serde_json::json!({"code": w}))
            .collect();
        env["warnings"] = serde_json::Value::Array(codes_only.clone());
        serialized = serde_json::to_string(&env).unwrap_or_default();
        while serialized.len() > summary_max && !codes_only.is_empty() {
            codes_only.pop();
            env["warnings"] = serde_json::Value::Array(codes_only.clone());
            serialized = serde_json::to_string(&env).unwrap_or_default();
        }
    }
    serialized
}

/// CONTRACTS §2 error envelope as JSON text (shared CLI/MCP bytes).
pub fn render_error_envelope(command: &str, err: &ServiceError) -> String {
    let (code, _exit) = err.code_and_exit();
    serde_json::json!({
        "schema_version": fasttest_core::SCHEMA_VERSION,
        "command": command,
        "run_id": null,
        "status": null,
        "next": [],
        "error": {"code": code, "message": err.message(), "hint": err.hint()},
    })
    .to_string()
}

/// CONTRACTS §2 read-result envelope as JSON text. This is the
/// single construction both front ends serialize, which is what
/// makes MCP `structuredContent` byte-identical to CLI `--json`.
pub fn render_read_envelope(command: &str, result: &ReadResult) -> String {
    serde_json::json!({
        "schema_version": fasttest_core::SCHEMA_VERSION,
        "command": command,
        "run_id": result.run_id.as_ref().map(|id| id.as_str()),
        "status": crate::service::read::envelope_status(result),
        "data": result.data,
        "warnings": warning_objects(&result.warnings, &result.recovered_runs),
        "next": result.next,
    })
    .to_string()
}

/// Passing variants of a failing test: tests in the same file with
/// the same name whose suite parts or params differ from it in exactly
/// one place (pytest params, vitest/jest describe configs). Returns
/// the passing values at the part with the most variants, plus how many
/// variants pass out of all variants at that part. Siblings that only
/// share a suite are not variants: their names differ.
fn passing_variants(
    outcomes: &[fasttest_core::adapters::TestOutcomeRecord],
    failing: &fasttest_core::TestId,
) -> Option<(Vec<String>, usize, usize)> {
    let parts = |t: &fasttest_core::TestId| -> Vec<String> {
        let mut v = t.suite.clone();
        v.push(t.params.clone());
        v
    };
    let mine = parts(failing);
    // part index -> (passing values, variant count)
    let mut by_part: Vec<(Vec<String>, usize)> = vec![(Vec::new(), 0); mine.len()];
    for o in outcomes {
        let t = &o.test;
        if t.file != failing.file || t.name != failing.name {
            continue;
        }
        let theirs = parts(t);
        if theirs.len() != mine.len() {
            continue;
        }
        let mut diff = theirs
            .iter()
            .zip(&mine)
            .enumerate()
            .filter(|(_, (a, b))| a != b);
        let (Some((i, (value, _))), None) = (diff.next(), diff.next()) else {
            continue;
        };
        by_part[i].1 += 1;
        if o.outcome == fasttest_core::Outcome::Passed && !by_part[i].0.contains(value) {
            by_part[i].0.push(value.clone());
        }
    }
    let (passing, variants) = by_part
        .into_iter()
        .filter(|(p, _)| !p.is_empty())
        .max_by_key(|(p, variants)| (*variants, p.len()))?;
    let n = passing.len();
    Some((passing, n, variants + 1))
}

/// The `failures` text row a group view renders to: its fold key
/// (same kind, site and masked headline share one row, ADR-036) and
/// the row's approximate byte length. Pages are sized with it.
pub(crate) fn failures_text_row(g: &serde_json::Value) -> (String, usize) {
    let headline = headline_for_text(g["message"].as_str().unwrap_or_default());
    let site = g["site"].as_str().unwrap_or_default();
    // A long error the code under test threw, word for word the same
    // at many test sites, is one cause: fold it across sites. The
    // immer trace paged 6 `failures` pages where 29 of 83 groups were
    // one `Got '[object Set]'` throw. Assertion texts stay per site.
    let thrown = headline.len() >= 40
        && !headline.contains("AssertionError")
        && !headline.starts_with("expected")
        && !headline.starts_with("assert");
    let key_site = if thrown { "*" } else { site };
    let key = format!(
        "{}|{key_site}|{}",
        g["kind"].as_str().unwrap_or_default(),
        mask_literals(&headline)
    );
    let len = 48 + g["ref"].as_str().map_or(0, str::len) + site.len() + headline.len();
    (key, len)
}

/// Text rendering of a read result (CLI text mode and MCP
/// `content[0].text`). Moved verbatim from `cli` in P2.
pub fn render_read_text(command: &str, result: &ReadResult) -> String {
    let data = &result.data;
    let mut out = String::new();
    match command {
        "failures" => {
            out.push_str(&format!(
                "run {} groups {} (page {})\n",
                result.run_id.as_ref().map_or("?", |id| id.as_str()),
                data["groups_total"],
                data["page"],
            ));
            // ADR-036: groups on this page with one site and one
            // masked headline render once with the sibling count.
            let mut rows: Vec<(String, Vec<&serde_json::Value>)> = Vec::new();
            for g in data["groups"].as_array().into_iter().flatten() {
                let key = failures_text_row(g).0;
                match rows.iter_mut().find(|(k, _)| *k == key) {
                    Some((_, members)) => members.push(g),
                    None => rows.push((key, vec![g])),
                }
            }
            for (_, members) in &rows {
                let g = members[0];
                let count: u64 = members.iter().filter_map(|m| m["count"].as_u64()).sum();
                let sites = members
                    .iter()
                    .map(|m| m["site"].as_str().unwrap_or_default())
                    .collect::<std::collections::BTreeSet<_>>()
                    .len();
                let similar = match (members.len(), sites) {
                    (1, _) => String::new(),
                    (n, 1) => format!(" (+{} similar)", n - 1),
                    (n, k) => format!(" (+{} similar at {} sites)", n - 1, k),
                };
                out.push_str(&format!(
                    "  {} {:?} {:?} x{} {}{similar}\n    {}\n",
                    g["ref"].as_str().unwrap_or_default(),
                    g["origin"].as_str().unwrap_or_default(),
                    g["kind"].as_str().unwrap_or_default(),
                    count,
                    g["site"].as_str().unwrap_or_default(),
                    headline_for_text(g["message"].as_str().unwrap_or_default()),
                ));
            }
            let total = data["groups_total"].as_u64().unwrap_or(0);
            let size = data["page_size"].as_u64().unwrap_or(0).max(1);
            let page = data["page"].as_u64().unwrap_or(1);
            let pages = total.div_ceil(size);
            if page < pages {
                out.push_str(&format!(
                    "page {page}/{pages}: next `fasttest failures --page {}`\n",
                    page + 1
                ));
            }
        }
        "detail" => {
            out.push_str(&format!(
                "{} total {} (offset {})\n",
                data["ref"].as_str().unwrap_or_default(),
                data["total"],
                data["offset"],
            ));
            if let Some(msg) = data["message"].as_str() {
                let headline = headline_for_text(msg);
                out.push_str(&format!("  {headline}\n"));
                for line in body_for_detail(msg, &headline) {
                    out.push_str(&format!("    {line}\n"));
                }
                if let Some(args) = crash_args(msg) {
                    out.push_str(&format!("    args: {args}\n"));
                }
            }
            if let Some(occs) = data["occurrences"].as_array() {
                for occ in occs {
                    out.push_str(&format!(
                        "  {}\n",
                        occ["test"].as_str().unwrap_or("(no test)")
                    ));
                    // User frames are the call path an agent reads next.
                    for f in occ["frames"].as_array().into_iter().flatten().take(6) {
                        if f["origin"].as_str() != Some("user") {
                            continue;
                        }
                        out.push_str(&format!(
                            "    at {}:{}{}\n",
                            f["file"].as_str().unwrap_or_default(),
                            f["line"],
                            f["func"]
                                .as_str()
                                .map(|x| format!(" {x}"))
                                .unwrap_or_default(),
                        ));
                    }
                }
            }
            out.push_str(&snippet_for_text(&data["snippet"]));
            if let Some(run) = data["run_id"].as_str() {
                out.push_str(&format!(
                    "full output: fasttest raw {run} --stream stdout\n"
                ));
            }
            out.push_str(&format!("history: {}\n", data["history"]));
        }
        "status" => {
            out.push_str(&format!(
                "{} tree_hash={}\n",
                if data["verified"].as_bool().unwrap_or(false) {
                    "verified"
                } else {
                    "unverified"
                },
                data["tree_hash"].as_str().unwrap_or("-"),
            ));
        }
        "plan" => {
            out.push_str(&format!("scope: {}\nspawns: false\n", data["scope"]));
        }
        "history" => {
            if let Some(entries) = data["entries"].as_array() {
                for e in entries {
                    out.push_str(&format!("{e}\n"));
                }
            }
            if out.is_empty() {
                out.push_str("no entries\n");
            }
        }
        "flaky" => {
            if let Some(entries) = data["flaky"].as_array() {
                for e in entries {
                    out.push_str(&format!(
                        "{} flips={}\n",
                        e["test"].as_str().unwrap_or_default(),
                        e["flips"]
                    ));
                }
            }
            if out.is_empty() {
                out.push_str("no flaky tests observed\n");
            }
        }
        "trust" => {
            out.push_str(&format!(
                "{}\n",
                if data["trusted"].as_bool().unwrap_or(false) {
                    format!("trusted {}", data["sha256"].as_str().unwrap_or_default())
                } else {
                    "untrusted".to_owned()
                }
            ));
        }
        "cancel" => {
            out.push_str(&format!(
                "cancelled={} phase={}\n",
                data["cancelled"],
                data["phase"].as_str().unwrap_or_default(),
            ));
        }
        "gc" | "reindex" | "doctor" => {
            if let Some(checks) = data["checks"].as_array() {
                for c in checks {
                    out.push_str(&format!(
                        "{}: {} ({})\n",
                        c["name"].as_str().unwrap_or_default(),
                        if c["ok"].as_bool().unwrap_or(false) {
                            "ok"
                        } else {
                            "FAIL"
                        },
                        c["detail"].as_str().unwrap_or_default(),
                    ));
                }
            } else {
                out.push_str(&format!("{data}\n"));
            }
        }
        _ => out.push_str(&format!("{data}\n")),
    }
    out.trim_end().to_owned()
}

/// Compact argv for human text output by stripping fasttest's own
/// injected internal artifact/timeout flags (e.g. `--junitxml=.../runs/.../junit.xml`,
/// `-o junit_family=xunit1`, `-o faulthandler_timeout=...`).
fn compact_argv_for_text(argv: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(argv.len());
    let mut i = 0;
    while i < argv.len() {
        let a = &argv[i];
        if a.starts_with("--junitxml=") && a.contains("/runs/") && a.ends_with("/junit.xml") {
            i += 1;
            continue;
        }
        if a == "-o" && i + 1 < argv.len() {
            let next = &argv[i + 1];
            if next == "junit_family=xunit1" || next.starts_with("faulthandler_timeout=") {
                i += 2;
                continue;
            }
        }
        out.push(a.clone());
        i += 1;
    }
    out
}

/// Pick the most actionable single headline line for human text output.
/// Prefers pytest's `E   ...` root-cause line over a leading `def test_...`
/// signature, and appends the panic reason line when Rust emits a two-line
/// `thread '...' panicked at ...:` header. Does not affect JSON envelopes
/// or fingerprints.
pub(crate) fn headline_for_text(msg: &str) -> String {
    if let Some(e_line) = msg
        .lines()
        .filter_map(|l| l.trim_start().strip_prefix("E   "))
        .map(str::trim)
        .find(|s| !s.is_empty() && !s.starts_with('+'))
    {
        return e_line.to_owned();
    }
    let mut lines = msg.lines().map(str::trim).filter(|l| !l.is_empty());
    let first = lines.next().unwrap_or_default();
    if first.starts_with("thread '")
        && first.contains("panicked at ")
        && let Some(second) = lines.next()
    {
        if let Some(rest) = first.strip_prefix("thread '")
            && let Some((test_name, _)) = rest.split_once('\'')
        {
            return format!("{test_name}: {second}");
        }
        return format!("{first} {second}");
    }
    first.to_owned()
}

/// Source lines around the failure site, `>` on the failing line.
fn snippet_for_text(snippet: &serde_json::Value) -> String {
    let (Some(start), Some(lines)) = (snippet["start"].as_u64(), snippet["lines"].as_array())
    else {
        return String::new();
    };
    let highlight = snippet["highlight"].as_u64();
    let mut out = String::new();
    for (i, line) in lines.iter().enumerate() {
        let n = start + i as u64;
        let mark = if Some(n) == highlight { '>' } else { ' ' };
        out.push_str(&format!(
            "  {mark}{n:>5} | {}\n",
            line.as_str().unwrap_or_default()
        ));
    }
    out
}

/// Stack frames and runtime chatter that carry no evidence: JS
/// `at`/`❯` frames, Rust backtrace notes, Go goroutine stacks
/// (`goroutine 7 [running]:`, `testing.tRunner(...)`,
/// `\t/usr/lib/go/src/testing/testing.go:2123 +0x232`).
fn is_frame_noise(line: &str) -> bool {
    let t = line.trim();
    t.starts_with("at ")
        || t.starts_with("❯ ")
        || t.starts_with("note: ")
        || t.starts_with("stack backtrace")
        || t.starts_with("thread '")
        || t.starts_with("goroutine ")
        || t.starts_with("created by ")
        || t.starts_with("panic(")
        || (t.contains(".go:") && t.contains(" +0x"))
        || (t.ends_with(')')
            && t.split_once('(').is_some_and(|(head, _)| {
                head.contains('.') && !head.contains(' ') && !head.contains(':')
            }))
}

fn is_detail_noise(line: &str) -> bool {
    let t = line.trim();
    t == "Use -v to get more diff" || t.starts_with("Error Trace:") || t.starts_with("Full diff:")
}

/// Extract the first in-repo non-test `file:line` causal frame from `msg`
/// that differs from `site_file` and resolves inside `root` (T4 confined).
fn causal_src_frame(
    root: &Path,
    cache: &mut SnippetCache,
    msg: &str,
    site_file: &str,
) -> Option<(String, Option<String>)> {
    src_frames(root, cache, msg, site_file, 1)
        .into_iter()
        .next()
}

/// When the causal frame is a bare `throw`/`raise` (an error helper like
/// immer's `die()`), its line only repeats the message; the caller one
/// frame out holds the failing check. Returns that caller, if any.
fn thrower_caller(
    root: &Path,
    cache: &mut SnippetCache,
    msg: &str,
    site_file: &str,
    frame_line: Option<&str>,
) -> Option<(String, Option<String>)> {
    let t = frame_line?.trim_start();
    if !(t.starts_with("throw ") || t.starts_with("raise ")) {
        return None;
    }
    src_frames(root, cache, msg, site_file, 2)
        .into_iter()
        .nth(1)
}

/// When `loc` (`file:line`) is an `else` branch (`} else die(1, base)`),
/// the `if` header that sent control there: the check that failed. In
/// the immer trace the `from:` line showed only the `else`, and the
/// `isDraftable` check above it was the bug.
fn else_guard(root: &Path, cache: &mut SnippetCache, loc: &str) -> Option<(String, String)> {
    let (file, line) = loc.rsplit_once(':')?;
    let line: usize = line.parse().ok()?;
    let text = String::from_utf8_lossy(cache.load(root, file)?).into_owned();
    let lines: Vec<&str> = text.lines().collect();
    let at = *lines.get(line.checked_sub(1)?)?;
    let t = at.trim_start();
    let is_else = t.starts_with("} else") || t.starts_with("else");
    if !is_else || t.contains("else if") {
        return None;
    }
    let indent = at.len() - t.len();
    for i in (line.saturating_sub(60)..line - 1).rev() {
        let l = lines[i];
        let lt = l.trim_start();
        if lt.is_empty() {
            continue;
        }
        let li = l.len() - lt.len();
        if li < indent {
            return None;
        }
        if li == indent && (lt.starts_with("if ") || lt.starts_with("if(")) {
            let code: String = lt.chars().take(120).collect();
            return Some((format!("{file}:{}", i + 1), code));
        }
    }
    None
}

/// Where the first function called in a guard is defined
/// (`if (isDraftable(base))` -> `src/utils/common.ts:51`), searched
/// under the guard file's top-level dir, same extension, bounded.
fn guard_callee_def(root: &Path, guard_file: &str, code: &str) -> Option<(String, String)> {
    let cond = code.split_once('(').map_or(code, |(_, r)| r);
    let cond = cond.trim_start_matches(['!', '(', ' ']);
    let name: String = cond
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    if name.len() < 3 || !cond[name.len()..].starts_with('(') {
        return None;
    }
    let ext = Path::new(guard_file).extension()?.to_str()?;
    let top = guard_file.split('/').next()?;
    let canon_root = std::fs::canonicalize(root).ok()?;
    let base = confine_path(&canon_root, &std::fs::canonicalize(root.join(top)).ok()?).ok()?;
    let starts = [
        format!("function {name}("),
        format!("export function {name}("),
        format!("def {name}("),
        format!("func {name}("),
        format!("fn {name}("),
        format!("pub fn {name}("),
        format!("export const {name} ="),
        format!("const {name} ="),
    ];
    let mut stack = vec![base];
    let mut seen = 0;
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<_> = rd.filter_map(|e| e.ok()).map(|e| e.path()).collect();
        entries.sort();
        for path in entries {
            let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if fname.starts_with('.') || fname == "node_modules" {
                continue;
            }
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            seen += 1;
            if seen > 500 {
                return None;
            }
            if path.extension().and_then(|e| e.to_str()) != Some(ext) {
                continue;
            }
            let rel = path
                .strip_prefix(&canon_root)
                .ok()?
                .to_string_lossy()
                .into_owned();
            if is_test_path(&rel) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            for (i, l) in text.lines().enumerate() {
                let lt = l.trim_start();
                if starts.iter().any(|s| lt.starts_with(s.as_str())) {
                    let sig: String = lt.trim_end_matches('{').trim().chars().take(120).collect();
                    return Some((format!("{rel}:{}", i + 1), sig));
                }
            }
        }
    }
    None
}

/// Up to `max` distinct in-repo non-test source frames, innermost first.
fn src_frames(
    root: &Path,
    cache: &mut SnippetCache,
    msg: &str,
    site_file: &str,
    max: usize,
) -> Vec<(String, Option<String>)> {
    let mut found: Vec<(String, Option<String>)> = Vec::new();
    // pytest prints frames outermost first; the caller nearest the
    // crash is the last one. Other stacks (JS, Go) list innermost first.
    let pytest_order = msg.contains(": in ") && msg.lines().any(|l| l.starts_with("E "));
    let lines: Vec<&str> = if pytest_order {
        msg.lines().rev().collect()
    } else {
        msg.lines().collect()
    };
    for line in lines {
        for raw_tok in line.split(|c: char| {
            c.is_whitespace() || matches!(c, '(' | ')' | '[' | ']' | ',' | '"' | '\'')
        }) {
            let tok = raw_tok.trim_start_matches("./");
            if tok.is_empty() || !tok.contains(':') {
                continue;
            }
            // Strip absolute root prefix if present
            let rel = if let Some(stripped) = tok.strip_prefix(&format!("{}/", root.display())) {
                stripped
            } else {
                tok
            };
            let Some((file, rest)) = rel.split_once(':') else {
                continue;
            };
            let line_str = rest.split(':').next().unwrap_or("");
            let Ok(line_no) = line_str.parse::<u32>() else {
                continue;
            };
            if line_no == 0 || file == site_file || is_test_path(file) {
                continue;
            }
            if !matches!(
                Path::new(file).extension().and_then(|e| e.to_str()),
                Some("rs" | "go" | "py" | "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs")
            ) {
                continue;
            }
            if let Some(snip) = cache.snippet_for_site(root, file, line_no) {
                let idx = snip.highlight_line.saturating_sub(snip.start_line) as usize;
                let src_line = snip.lines.get(idx).map(|s| s.trim().to_owned());
                let key = format!("{file}:{line_no}");
                if !found.iter().any(|(k, _)| *k == key) {
                    found.push((key, src_line));
                    if found.len() >= max {
                        return found;
                    }
                }
            }
        }
    }
    found
}

/// Argument values of the crashing frame in a pytest long traceback
/// (`challenge = _DigestAuthChallenge(algorithm='MD5"', ...)`): the
/// bad value often names the upstream bug when the crash site does
/// not. `self` is skipped; the joined line is capped.
fn crash_args(msg: &str) -> Option<String> {
    const MAX_CHARS: usize = 240;
    let last = msg.rfind("\n_ _ _")?;
    let mut args = Vec::new();
    for line in msg[last + 1..].lines().skip(1) {
        let t = line.trim_end();
        if t.is_empty() {
            if args.is_empty() {
                continue;
            }
            break;
        }
        let Some((name, value)) = t.split_once(" = ") else {
            break;
        };
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            break;
        }
        if name != "self" {
            args.push(format!("{name} = {value}"));
        }
    }
    if args.is_empty() {
        return None;
    }
    let joined = args.join("; ");
    Some(if joined.chars().count() > MAX_CHARS {
        format!("{}…", joined.chars().take(MAX_CHARS).collect::<String>())
    } else {
        joined
    })
}

/// Deepest `test_file:N` frame in a failure message, when the site
/// is elsewhere (pytest's site is the crash frame, often library
/// code; the agent still needs the test line that called it).
fn test_frame(msg: &str, test_file: &str, site_file: &str) -> Option<String> {
    if test_file.is_empty() || test_file == site_file {
        return None;
    }
    let needle = format!("{test_file}:");
    msg.match_indices(&needle)
        .filter_map(|(i, _)| {
            let before = msg[..i].chars().next_back();
            if before.is_some_and(|c| !(c.is_whitespace() || matches!(c, '"' | '\'' | '(' | '/'))) {
                return None;
            }
            let digits: String = msg[i + needle.len()..]
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            digits
                .parse::<u32>()
                .ok()
                .filter(|n| *n > 0)
                .map(|n| format!("{test_file}:{n}"))
        })
        .last()
}

/// Source of the test-frame line (`file:line`). When the line sits in a
/// `with ...:` block (`with pytest.raises(UnsupportedProtocol):`), the
/// block header comes first: it states what the test expected, which the
/// crash elsewhere never shows.
/// Repo-relative dir of a failing Go test's package, from `go.mod`
/// (`""` for the module root). Go prints `t.Errorf` sites as a bare
/// file name relative to that dir.
fn go_pkg_dir(root: &Path, test: &fasttest_core::TestId) -> Option<String> {
    if test.ecosystem != fasttest_core::Ecosystem::Go {
        return None;
    }
    let pkg = test.suite.first()?;
    let gomod = std::fs::read_to_string(root.join("go.mod")).ok()?;
    let module = gomod
        .lines()
        .find_map(|l| l.trim().strip_prefix("module "))?
        .trim()
        .trim_matches('"');
    if pkg == module {
        return Some(String::new());
    }
    let dir = pkg.strip_prefix(module)?.strip_prefix('/')?;
    (!dir
        .split('/')
        .any(|p| p.is_empty() || p == "." || p == ".."))
    .then(|| dir.to_owned())
}

fn join_dir(dir: &str, file: &str) -> String {
    if dir.is_empty() {
        file.to_owned()
    } else {
        format!("{dir}/{file}")
    }
}

/// The function a Go test is named after (`TestDir/sub` -> `func Dir`),
/// found in the package's non-test files: `file:line` and its signature.
/// In the hugo trace the agent spent 4 of 13 turns grepping for these.
fn go_subject(root: &Path, dir: &str, test_name: &str) -> Option<(String, String)> {
    let sym = test_name.split('/').next()?.strip_prefix("Test")?;
    let sym = sym.strip_prefix('_').unwrap_or(sym);
    let mut lower = sym.to_owned();
    if let Some(first) = lower.get_mut(..1) {
        first.make_ascii_lowercase();
    }
    if sym.is_empty() {
        return None;
    }
    let canon_root = std::fs::canonicalize(root).ok()?;
    let pkg_dir = confine_path(&canon_root, &std::fs::canonicalize(root.join(dir)).ok()?).ok()?;
    let mut files: Vec<_> = std::fs::read_dir(pkg_dir)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".go") && !n.ends_with("_test.go"))
        .collect();
    files.sort();
    // Plain functions first: `TestDir` calls `Dir(...)`, not `x.Dir`.
    for (name, method) in [
        (sym, false),
        (lower.as_str(), false),
        (sym, true),
        (lower.as_str(), true),
    ] {
        for file in &files {
            let rel = join_dir(dir, file);
            let Ok(text) = std::fs::read_to_string(root.join(&rel)) else {
                continue;
            };
            for (i, line) in text.lines().enumerate() {
                let Some(rest) = line.strip_prefix("func ") else {
                    continue;
                };
                // Skip a method receiver: `func (p *T) Name(`.
                let rest = match (rest.strip_prefix('('), method) {
                    (Some(r), true) => r
                        .split_once(')')
                        .map_or("", |(_, after)| after.trim_start()),
                    (None, false) => rest,
                    _ => continue,
                };
                if rest
                    .strip_prefix(name)
                    .is_some_and(|r| r.starts_with(['(', '[']))
                {
                    let sig: String = line
                        .trim_end_matches('{')
                        .trim()
                        .chars()
                        .take(120)
                        .collect();
                    return Some((format!("{rel}:{}", i + 1), sig));
                }
            }
        }
    }
    None
}

fn test_frame_code(root: &Path, cache: &mut SnippetCache, frame: &str) -> Option<String> {
    let (file, line) = frame.rsplit_once(':')?;
    let snip = cache.snippet_for_site(root, file, line.parse().ok()?)?;
    let idx = snip.highlight_line.checked_sub(snip.start_line)? as usize;
    let cur = snip.lines.get(idx)?.trim();
    if cur.is_empty() {
        return None;
    }
    let prev = idx
        .checked_sub(1)
        .and_then(|i| snip.lines.get(i))
        .map(|l| l.trim())
        .filter(|l| l.starts_with("with ") && l.ends_with(':'));
    let code = match prev {
        Some(p) => format!("{p} {cur}"),
        None => cur.to_owned(),
    };
    Some(code.chars().take(160).collect())
}

/// Up to four lines after the headline that carry the actual
/// evidence: pytest's other `E` lines (`+  where -1 = add(2, 3)`),
/// a Rust panic's `left:`/`right:`, a JS `- Expected`/`+ Received`
/// diff. Stack frames and source echo are dropped; each line is
/// capped so one huge value cannot flood the summary.
fn details_for_text(msg: &str, headline: &str) -> Vec<String> {
    const MAX_LINES: usize = 4;
    const MAX_CHARS: usize = 160;
    let cap = |l: &str| -> String {
        if l.chars().count() > MAX_CHARS {
            format!("{}…", l.chars().take(MAX_CHARS).collect::<String>())
        } else {
            l.to_owned()
        }
    };
    let e_lines: Vec<&str> = msg
        .lines()
        .filter_map(|l| l.trim_start().strip_prefix("E "))
        .map(str::trim)
        .filter(|l| !l.is_empty() && !is_detail_noise(l))
        .collect();
    let candidates: Vec<&str> = if e_lines.is_empty() {
        msg.lines()
            .map(str::trim_end)
            .filter(|l| !l.trim().is_empty())
            .skip_while(|l| !headline.ends_with(l.trim()) && !l.trim().ends_with(headline))
            .skip(1)
            .filter(|l| !is_frame_noise(l) && !is_detail_noise(l))
            .collect()
    } else {
        e_lines.into_iter().collect()
    };
    let mut seen: Vec<String> = vec![headline.trim().to_owned()];
    fold_labels(&candidates)
        .into_iter()
        .filter(|l| {
            let t = l.trim().to_owned();
            let fresh = !seen.contains(&t);
            seen.push(t);
            fresh
        })
        .take(MAX_LINES)
        .map(|l| cap(&l))
        .collect()
}

/// Go quicktest prints `got:` on one line and the value on the next;
/// fold each bare `label:` with its value (`got: "/test"`) and drop
/// the `stack:` section, so got/want fit in the detail lines.
fn fold_labels(lines: &[&str]) -> Vec<String> {
    let is_label = |t: &str| {
        t.len() > 1
            && t.len() <= 12
            && t.ends_with(':')
            && t[..t.len() - 1].chars().all(|c| c.is_ascii_alphabetic())
    };
    let mut out = Vec::new();
    let mut it = lines.iter().peekable();
    while let Some(l) = it.next() {
        let t = l.trim();
        if t == "stack:" {
            while it
                .peek()
                .is_some_and(|n| n.starts_with(char::is_whitespace) && !is_label(n.trim()))
            {
                it.next();
            }
            continue;
        }
        if is_label(t)
            && let Some(v) = it.next_if(|n| !is_label(n.trim()))
        {
            out.push(format!("{t} {}", v.trim()));
            continue;
        }
        out.push((*l).to_owned());
    }
    out
}

/// Message body for `detail` text: pytest `E` lines when present
/// (the source dump above them is noise), else the message lines,
/// capped so a huge message cannot flood the page.
fn body_for_detail(msg: &str, headline: &str) -> Vec<String> {
    const MAX_LINES: usize = 40;
    const MAX_CHARS: usize = 200;
    let e_lines: Vec<&str> = msg
        .lines()
        .filter_map(|l| l.trim_start().strip_prefix("E "))
        .map(str::trim_end)
        .collect();
    let lines: Vec<&str> = if e_lines.is_empty() {
        msg.lines().map(str::trim_end).collect()
    } else {
        e_lines
    };
    let lines: Vec<&str> = lines
        .into_iter()
        .filter(|l| !l.trim().is_empty() && l.trim() != headline.trim() && !is_detail_noise(l))
        .collect();
    fold_labels(&lines)
        .into_iter()
        .take(MAX_LINES)
        .map(|l| {
            if l.chars().count() > MAX_CHARS {
                format!("{}…", l.chars().take(MAX_CHARS).collect::<String>())
            } else {
                l
            }
        })
        .collect()
}

/// One trailing line telling an agent what a non-zero exit means and
/// the exact next command. Exit 7 is a pass that is not full-suite
/// verified; agents read any non-zero exit as a crash without it.
/// `causes` is the number of distinct causes the summary shows; with
/// more than one, the line says to fix the top cause and rerun before
/// hunting the rest (live A/B trace, run 8: on 314 failures in 50
/// groups the agent read 14 whole source files before its first edit;
/// one fix and a rerun left 21 failures in 3 groups).
fn next_for_text(outcome: &RunOutcome, causes: usize) -> Option<String> {
    use fasttest_core::{ScopeKind, Verdict};
    let status = &outcome.status;
    match status.verdict() {
        // ADR-031: the caller chose the scope; no full-suite nudge.
        Verdict::Passed
            if status.exit_code() == 0 && status.scope_kind() == ScopeKind::Filtered =>
        {
            Some("status: scoped_pass (full suite not run)".to_owned())
        }
        Verdict::Passed | Verdict::PassedWithFlaky if !status.verified() => {
            let why = match status.scope_kind() {
                ScopeKind::Filtered => "runner args selected part of the suite",
                ScopeKind::Affected => "only affected tests ran",
                ScopeKind::Rerun => "only previously failed tests ran",
                ScopeKind::Wrap => "wrap is never verified",
                ScopeKind::Full => "evidence below the verified bar (see warnings)",
            };
            let next = match status.scope_kind() {
                ScopeKind::Wrap => String::new(),
                ScopeKind::Full => " next: fasttest verify".to_owned(),
                _ => " next: fasttest run (full suite)".to_owned(),
            };
            Some(format!(
                "unverified pass (exit {}, not a crash): {why}.{next}",
                status.exit_code()
            ))
        }
        Verdict::Failed if !outcome.groups.is_empty() => {
            let base = if outcome.duration_ms < 15_000 {
                "next: fix the sites above, then `fasttest run`"
            } else {
                "next: fix the sites above, `fasttest rerun` (failed tests only), then `fasttest run`"
            };
            Some(if causes > 1 {
                format!(
                    "{base}\none bug often fails many groups: fix what the sites show, \
                     and if a cause is unclear, fix the top one and rerun before reading more code"
                )
            } else {
                base.to_owned()
            })
        }
        _ => None,
    }
}

/// Text rendering of a run outcome (CLI text mode and MCP
/// `content[0].text`). Moved verbatim from `cli` in P2; the derived
/// strings are redacted + sanitized like the JSON path (T3/ADR-022),
/// so text mode never leaks what `--json` hides.
/// Target size of a failing run's text summary (ADR-033), under the
/// 4096 B summary budget with room for the trailing `next:` line.
const TEXT_FILL_BYTES: usize = 3700;
/// With many causes, the detailed view stops past this size so the
/// rest of the budget lists every remaining cause on one line.
const DETAIL_BYTES: usize = 1900;

/// Paths that are test code, not the code under test.
fn is_test_path(p: &str) -> bool {
    let low = p.to_ascii_lowercase();
    low.starts_with("tests/")
        || low.starts_with("test/")
        || low.starts_with("__tests__/")
        || low.contains("/tests/")
        || low.contains("/test/")
        || low.contains("/__tests__/")
        || low.ends_with("_test.go")
        || low.contains(".test.")
        || low.contains(".spec.")
        || Path::new(&low)
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("test_") || n == "conftest.py")
}

/// `s` with quoted literals and digit runs masked, so one cause hit
/// with different values keys the same (`KeyError: 'MD5"'` and
/// `KeyError: 'SHA"'`).
fn mask_literals(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut quote: Option<char> = None;
    let mut prev_digit = false;
    for c in s.chars() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
                out.push(c);
            }
            continue;
        }
        if c.is_ascii_digit() {
            if !prev_digit {
                out.push('0');
            }
            prev_digit = true;
            continue;
        }
        prev_digit = false;
        out.push(c);
        if matches!(c, '\'' | '"' | '`') {
            quote = Some(c);
            out.push('…');
        }
    }
    out
}

/// Cause key for the text rollup (ADR-036): test failures only
/// (build and lint lines at one site are often distinct errors).
fn cause_key(
    g: &fasttest_core::AmbGroup,
    root: Option<&Path>,
    cache: Option<&mut SnippetCache>,
) -> Option<String> {
    let rep = &g.group.representative;
    rep.test.as_ref()?;
    let site = rep.site.as_ref()?;
    let mut anchor = format!("{}:{}", site.file, site.line);
    if is_test_path(&site.file)
        && let (Some(r), Some(c)) = (root, cache)
        && let Some((frame, _)) = causal_src_frame(r, c, &rep.message, &site.file)
    {
        anchor = frame;
    }
    Some(format!(
        "{:?}|{:?}|{anchor}|{}",
        rep.origin,
        rep.kind,
        mask_literals(&headline_for_text(&rep.message))
    ))
}

pub fn render_run_text(
    command: &str,
    outcome: &RunOutcome,
    root: Option<&Path>,
    secrets: &[String],
    patterns: &[&str],
) -> String {
    const MAX_TEXT_GROUPS: usize = 8;
    let verdict = outcome.status.verdict();
    if verdict == fasttest_core::Verdict::Passed
        && outcome.groups.is_empty()
        && outcome.warnings.is_empty()
        && outcome.raw_limit.is_none()
    {
        let passed = outcome.result.totals.passed;
        let head = if passed > 0 {
            format!("ok {passed} passed ({}ms)", outcome.duration_ms)
        } else {
            format!("ok ({}ms)", outcome.duration_ms)
        };
        return match next_for_text(outcome, 0) {
            Some(next) => format!("{head}\n{next}"),
            None => head,
        };
    }

    let mut out = String::new();
    if outcome.groups.is_empty() {
        let argv: Vec<String> = compact_argv_for_text(&outcome.argv)
            .iter()
            .map(|a| derived_text(a, secrets, patterns))
            .collect();
        out.push_str(&format!("argv: {}\n", argv.join(" ")));
    }
    let t = &outcome.result.totals;
    let counts = if t.failed + t.errored + t.passed > 0 {
        format!(
            ", {} failed/{} passed, {}ms",
            t.failed + t.errored,
            t.passed,
            outcome.duration_ms
        )
    } else {
        String::new()
    };
    out.push_str(&format!(
        "{} {} (run {}, exit {}{})\n",
        command,
        serde_json::to_string(&verdict).unwrap_or_default(),
        outcome.run_id.as_str(),
        outcome.status.exit_code(),
        counts,
    ));
    let mut cache = root.map(SnippetCache::new);
    let total_groups = outcome.groups.len();
    // ADR-036: test groups with one cause (same anchor, same headline
    // once quoted values and numbers are masked) render once, so the
    // slots go to distinct causes. The anchor is the site, or the
    // first source frame when the site is a test file (one library
    // bug hit from many test lines). Presentation only: groups and
    // fingerprints stay distinct (ADR-006). Rank order is kept.
    let mut clusters: Vec<(Option<String>, Vec<&fasttest_core::AmbGroup>)> = Vec::new();
    for g in &outcome.groups {
        let key = cause_key(g, root, cache.as_mut());
        match clusters
            .iter_mut()
            .find(|(k, _)| key.is_some() && *k == key)
        {
            Some((_, members)) => members.push(g),
            None => clusters.push((key, vec![g])),
        }
    }
    let mut shown_groups = 0;
    // Wrap groups are heuristic line hits; when the raw backfill
    // follows (ADR-033) it carries the same lines with their context.
    let max_groups =
        if outcome.framework == fasttest_core::Framework::Generic && outcome.run_dir.is_some() {
            3
        } else {
            MAX_TEXT_GROUPS
        };
    let mut shown_causes = 0;
    for (ci, (_, members)) in clusters.iter().take(max_groups).enumerate() {
        // Many causes: stop the detailed view early so every cause
        // still gets a line below (multi-bug runs need the full map).
        if ci > 0 && clusters.len() > max_groups.min(4) && out.len() > DETAIL_BYTES {
            break;
        }
        shown_causes += 1;
        let g = members[0];
        shown_groups += members.len();
        let rep = &g.group.representative;
        // Go `t.Errorf` sites are bare file names: show and read them
        // under the package dir (text only; the stored site is unchanged).
        let go_dir = root
            .zip(rep.test.as_ref())
            .and_then(|(r, t)| go_pkg_dir(r, t));
        let site_file = rep.site.as_ref().map(|s| match &go_dir {
            Some(d)
                if !s.file.contains('/')
                    && root.is_some_and(|r| r.join(join_dir(d, &s.file)).is_file()) =>
            {
                join_dir(d, &s.file)
            }
            _ => s.file.clone(),
        });
        let site = rep
            .site
            .as_ref()
            .zip(site_file.as_ref())
            .map(|(s, f)| derived_text(&format!("{}:{}", f, s.line), secrets, patterns))
            .unwrap_or_default();
        let test_tag = g
            .occurrences
            .iter()
            .find_map(|o| o.test.as_ref())
            .map(|t| derived_text(&test_label(t), secrets, patterns))
            .unwrap_or_default();
        // The full group ref, so `fasttest detail <ref>` works when
        // copied straight from text output.
        let mut reference = format_group_ref(&outcome.run_id, g.group.fp_strict.as_str());
        if g.is_flaky {
            // Pass and fail at the same tree: retry before editing code.
            reference.push_str(" flaky");
        }
        if test_tag.is_empty() {
            out.push_str(&format!(
                "  {:?} {:?} x{} {} {}\n",
                rep.origin, rep.kind, g.group.count, site, reference
            ));
        } else {
            out.push_str(&format!(
                "  {:?} {:?} x{} {} [{}] {}\n",
                rep.origin, rep.kind, g.group.count, site, test_tag, reference
            ));
        }
        if let (Some(r), Some(c), Some(s)) = (root, cache.as_mut(), rep.site.as_ref()) {
            let file = site_file.as_deref().unwrap_or(&s.file);
            if let Some(snip) = c.snippet_for_site(r, file, s.line) {
                let idx = snip.highlight_line.saturating_sub(snip.start_line) as usize;
                // The top three causes get one line of context each side.
                let ctx = usize::from(ci < 3);
                for (i, src_line) in snip
                    .lines
                    .iter()
                    .enumerate()
                    .skip(idx.saturating_sub(ctx))
                    .take(idx.min(ctx) + 1 + ctx)
                {
                    let trimmed = src_line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let clipped: String = if trimmed.chars().count() > 140 {
                        format!("{}…", trimmed.chars().take(140).collect::<String>())
                    } else {
                        trimmed.to_owned()
                    };
                    let mark = if i == idx { '>' } else { '|' };
                    out.push_str(&format!(
                        "    {mark} {}\n",
                        derived_text(&clipped, secrets, patterns)
                    ));
                }
            }
            if let Some((frame, frame_line)) = causal_src_frame(r, c, &rep.message, &s.file) {
                let caller = thrower_caller(r, c, &rep.message, &s.file, frame_line.as_deref());
                if let Some(fl) = frame_line.filter(|l| !l.is_empty()) {
                    let clipped: String = if fl.chars().count() > 120 {
                        format!("{}…", fl.chars().take(120).collect::<String>())
                    } else {
                        fl
                    };
                    out.push_str(&format!(
                        "    src: {} | {}\n",
                        derived_text(&frame, secrets, patterns),
                        derived_text(&clipped, secrets, patterns)
                    ));
                } else {
                    out.push_str(&format!(
                        "    src: {}\n",
                        derived_text(&frame, secrets, patterns)
                    ));
                }
                if let Some((cf, cl)) = caller {
                    let cl: String = cl.unwrap_or_default().chars().take(120).collect();
                    out.push_str(&format!(
                        "    from: {} | {}\n",
                        derived_text(&cf, secrets, patterns),
                        derived_text(&cl, secrets, patterns)
                    ));
                    if let Some((gl, gc)) = else_guard(r, c, &cf) {
                        out.push_str(&format!(
                            "    guard: {} | {}\n",
                            derived_text(&gl, secrets, patterns),
                            derived_text(&gc, secrets, patterns)
                        ));
                        let gfile = gl.rsplit_once(':').map_or(gl.as_str(), |(f, _)| f);
                        if let Some((dl, dc)) = guard_callee_def(r, gfile, &gc) {
                            out.push_str(&format!(
                                "    def: {} | {}\n",
                                derived_text(&dl, secrets, patterns),
                                derived_text(&dc, secrets, patterns)
                            ));
                        }
                    }
                }
            }
        }
        if let Some(frame) = rep
            .test
            .as_ref()
            .zip(rep.site.as_ref())
            .and_then(|(t, s)| test_frame(&rep.message, &t.file, &s.file))
        {
            let code = root
                .zip(cache.as_mut())
                .and_then(|(r, c)| test_frame_code(r, c, &frame));
            match code {
                Some(code) => out.push_str(&format!(
                    "    test: {} | {}\n",
                    derived_text(&frame, secrets, patterns),
                    derived_text(&code, secrets, patterns)
                )),
                None => out.push_str(&format!(
                    "    test: {}\n",
                    derived_text(&frame, secrets, patterns)
                )),
            }
        }
        if let Some((loc, sig)) = root
            .zip(go_dir.as_deref())
            .zip(rep.test.as_ref())
            .filter(|_| {
                site_file
                    .as_deref()
                    .is_some_and(|f| f.ends_with("_test.go"))
            })
            .and_then(|((r, d), t)| go_subject(r, d, &t.name))
        {
            out.push_str(&format!(
                "    subject: {} | {}\n",
                derived_text(&loc, secrets, patterns),
                derived_text(&sig, secrets, patterns)
            ));
        }
        let headline = headline_for_text(&rep.message);
        out.push_str(&format!(
            "    {}\n",
            derived_text(&headline, secrets, patterns)
        ));
        if let Some(args) = crash_args(&rep.message) {
            out.push_str(&format!(
                "    args: {}\n",
                derived_text(&args, secrets, patterns)
            ));
        }
        for detail in details_for_text(&rep.message, &headline) {
            out.push_str(&format!(
                "      {}\n",
                derived_text(&detail, secrets, patterns)
            ));
        }
        // Top causes: which variants of the failing test pass. The
        // contrast (only `no-host` fails; 8 of 9 configs fail) is
        // what agents otherwise rerun or read code to find out.
        if ci < 3
            && let Some((passing, pass, total)) = rep
                .test
                .as_ref()
                .and_then(|t| passing_variants(&outcome.result.outcomes, t))
        {
            let shown: Vec<String> = passing
                .iter()
                .take(3)
                .map(|v| {
                    let v = if v.is_empty() { "(none)" } else { v.as_str() };
                    let v: String = if v.chars().count() > 100 {
                        format!("{}…", v.chars().take(100).collect::<String>())
                    } else {
                        v.to_owned()
                    };
                    derived_text(&format!("[{v}]"), secrets, patterns)
                })
                .collect();
            let more = if passing.len() > 3 {
                format!(" +{}", passing.len() - 3)
            } else {
                String::new()
            };
            out.push_str(&format!(
                "    passes: {}{more} ({pass} of {total} variants pass)\n",
                shown.join(", ")
            ));
        }
        if members.len() > 1 {
            const MAX_SIMILAR_LABELS: usize = 3;
            let labels: Vec<String> = members[1..]
                .iter()
                .filter_map(|m| m.occurrences.iter().find_map(|o| o.test.as_ref()))
                .take(MAX_SIMILAR_LABELS)
                .map(|t| {
                    let l = test_label(t);
                    let l = if l.chars().count() > 90 {
                        format!(
                            "…{}",
                            l.chars().skip(l.chars().count() - 89).collect::<String>()
                        )
                    } else {
                        l
                    };
                    derived_text(&l, secrets, patterns)
                })
                .collect();
            let tail = if labels.is_empty() {
                String::new()
            } else {
                format!(" [{}]", labels.join(", "))
            };
            out.push_str(&format!("    +{} similar{}\n", members.len() - 1, tail));
        }
    }
    // One line per remaining cause while the budget lasts.
    let mut rest = clusters.iter().skip(shown_causes).peekable();
    if rest.peek().is_some() {
        out.push_str("more causes:\n");
    }
    while let Some((_, members)) = rest.peek() {
        if out.len() + 160 > TEXT_FILL_BYTES - 300 {
            break;
        }
        let rep = &members[0].group.representative;
        let site = rep
            .site
            .as_ref()
            .map(|s| format!("{}:{}", s.file, s.line))
            .unwrap_or_default();
        let count: u32 = members.iter().map(|m| m.group.count).sum();
        let mut headline = headline_for_text(&rep.message);
        if headline.chars().count() > 110 {
            headline = format!("{}…", headline.chars().take(110).collect::<String>());
        }
        let similar = if members.len() > 1 {
            format!(" (+{} similar)", members.len() - 1)
        } else {
            String::new()
        };
        out.push_str(&format!(
            "  x{count} {} {}{similar}\n",
            derived_text(&site, secrets, patterns),
            derived_text(&headline, secrets, patterns)
        ));
        shown_groups += members.len();
        rest.next();
    }
    if total_groups > shown_groups {
        out.push_str(&format!(
            "  ... +{} more groups (run `fasttest failures`)\n",
            total_groups - shown_groups
        ));
    }
    for w in &outcome.warnings {
        out.push_str(&format!("warning: {w}\n"));
    }
    if let Some(limit) = &outcome.raw_limit {
        out.push_str(&format!(
            "raw limit: {} cap={} overshoot={} truncated={} after_exit={}\n",
            limit.reason, limit.cap_bytes, limit.overshoot_bytes, limit.truncated, limit.after_exit,
        ));
    }
    // ADR-033: a failing run fills the rest of the budget with raw
    // evidence (assertion diffs, compiler errors, the output tail).
    let code = outcome.status.exit_code();
    if code != 0
        && code != 7
        && let Some(dir) = &outcome.run_dir
        && out.len() + 200 < TEXT_FILL_BYTES
    {
        let lines = super::excerpt::raw_excerpt(dir, &out, TEXT_FILL_BYTES - out.len() - 120);
        if !lines.is_empty() {
            out.push_str("raw:\n");
            for l in lines {
                out.push_str(&format!("    {}\n", derived_text(&l, secrets, patterns)));
            }
        }
    }
    if command != "status"
        && let Some(next) = next_for_text(outcome, clusters.len())
    {
        out.push_str(&next);
    }
    out.trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use fasttest_core::{
        DeriveInput, Evidence, ExitAgreement, Framework, InvocationKind, ParseResult, Reason,
        RunId, RunStatus, Scope, ScopeKind, TestTotals, Verdict,
    };

    fn fake_run_id(n: usize) -> RunId {
        RunId::new(format!("01J000000000000000000{n:05}"))
    }

    fn sample_outcome(recovered_count: usize, scope_reasons: Vec<String>) -> RunOutcome {
        let totals = TestTotals {
            passed: 12,
            failed: 1,
            ..TestTotals::default()
        };
        let derive = DeriveInput {
            scope_kind: ScopeKind::Full,
            candidate_verdict: Verdict::Failed,
            min_evidence: Evidence::Structured,
            exit_agreement: ExitAgreement::Agrees,
            invocation: InvocationKind::Test,
            tests_run: 13,
            error_diagnostics: 0,
            doctests_complete: true,
            plugin_loaded: false,
            allow_unverified: false,
            flaky_pass: false,
            allow_empty: false,
            scoped_pass: false,
        };
        let status = RunStatus::derive(derive);
        let result = ParseResult {
            diagnostics: Vec::new(),
            outcomes: Vec::new(),
            totals,
            candidate_verdict: Verdict::Failed,
            exit_agreement: ExitAgreement::Agrees,
            min_evidence: Evidence::Structured,
            doctests_complete: true,
            incomplete: false,
            warnings: Vec::new(),
            lint_warnings: 0,
        };
        let recovered_runs: Vec<RunId> = (0..recovered_count).map(fake_run_id).collect();
        let warnings = if recovered_count > 0 {
            vec!["store_recovered".to_owned()]
        } else {
            Vec::new()
        };
        RunOutcome {
            run_id: fake_run_id(99_999),
            status,
            result,
            groups: Vec::new(),
            framework: Framework::Pytest,
            invocation: InvocationKind::Test,
            argv: vec!["pytest".to_owned()],
            duration_ms: 42,
            stdout_bytes: 512,
            stderr_bytes: 0,
            warnings,
            recovered_runs,
            scope: Scope::Full {
                reasons: scope_reasons.into_iter().map(Reason).collect(),
            },
            tree_hash: Some("a".repeat(64)),
            strategy_phases: Vec::new(),
            raw_limit: None,
            run_dir: None,
        }
    }

    #[test]
    fn warning_objects_summarizes_and_bounds_recovered_ids() {
        let one = vec![fake_run_id(1)];
        let ws = warning_objects(&["store_recovered".to_owned()], &one);
        assert_eq!(ws.len(), 1);
        assert_eq!(ws[0]["code"], "store_recovered");
        assert_eq!(ws[0]["count"], 1);
        assert_eq!(ws[0]["ids"], serde_json::json!([one[0].as_str()]));
        assert!(ws[0].get("truncated").is_none());

        let many: Vec<RunId> = (0..145).map(fake_run_id).collect();
        let ws_many = warning_objects(&["store_recovered".to_owned()], &many);
        assert_eq!(ws_many[0]["count"], 145);
        assert_eq!(
            ws_many[0]["ids"].as_array().map(Vec::len),
            Some(STORE_RECOVERED_MAX_IDS)
        );
        assert_eq!(ws_many[0]["truncated"], 145 - STORE_RECOVERED_MAX_IDS);

        let ws_zero = warning_objects_bounded(&["store_recovered".to_owned()], &many, 0);
        assert_eq!(ws_zero[0]["count"], 145);
        assert_eq!(ws_zero[0]["ids"], serde_json::json!([]));
        assert_eq!(ws_zero[0]["truncated"], 145);
    }

    #[test]
    fn render_json_stays_within_budget_and_keeps_totals_under_tight_and_minimal_paths() {
        // Normal tight budget (1024 B) with 145 recovered ids:
        // shrinks sample ids as needed, stays <= 1024 B, keeps totals/duration_ms/tree_hash.
        let outcome = sample_outcome(145, vec!["no_baseline".to_owned()]);
        let rendered = render_json(&outcome, Path::new("."), 1024, "run", &[], &[]);
        assert!(
            rendered.len() <= 1024,
            "tight budget overflow: {} B: {rendered}",
            rendered.len()
        );
        let env: serde_json::Value =
            serde_json::from_str(&rendered).unwrap_or_else(|e| panic!("valid json: {e}"));
        assert_eq!(env["data"]["totals"]["passed"], 12);
        assert_eq!(env["data"]["totals"]["failed"], 1);
        assert_eq!(env["data"]["duration_ms"], 42);
        assert_eq!(env["warnings"][0]["count"], 145);

        // Extreme scope reasons that force `render_minimal` at 1024 B:
        // still <= 1024 B and `data.totals` is never dropped.
        let huge_reasons = vec!["r".repeat(600)];
        let extreme = sample_outcome(145, huge_reasons);
        let min_rendered = render_json(&extreme, Path::new("."), 1024, "run", &[], &[]);
        assert!(
            min_rendered.len() <= 1024,
            "render_minimal overflow: {} B: {min_rendered}",
            min_rendered.len()
        );
        let min_env: serde_json::Value =
            serde_json::from_str(&min_rendered).unwrap_or_else(|e| panic!("valid json: {e}"));
        assert_eq!(min_env["data"]["totals"]["passed"], 12);
        assert_eq!(min_env["data"]["totals"]["failed"], 1);
    }

    #[test]
    fn compact_argv_strips_internal_junit_and_timeout_flags() {
        let argv: Vec<String> = [
            ".venv/bin/pytest",
            "--junitxml=/tmp/state/workspaces/abc/runs/01M9/junit.xml",
            "-o",
            "junit_family=xunit1",
            "-rfExX",
            "-o",
            "faulthandler_timeout=1785",
            "tests/test_fields.py",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let compact = compact_argv_for_text(&argv);
        assert_eq!(
            compact,
            vec![".venv/bin/pytest", "-rfExX", "tests/test_fields.py"]
        );
    }

    #[test]
    fn failing_text_backfills_raw_within_budget_and_redacts() {
        let dir = std::env::temp_dir().join(format!("ft-render-raw-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("mkdir: {e}"));
        let mut raw = String::new();
        for i in 0..400 {
            raw.push_str(&format!("collecting module number {i}\n"));
        }
        raw.push_str(
            "E       assert 3 == 4\nE        +  where 3 = add(1, 1) token=s3cr3t-tok-ABCDEFGH42\n",
        );
        raw.push_str("tests/test_x.py:12: AssertionError\n");
        std::fs::write(dir.join("stdout"), &raw).unwrap_or_else(|e| panic!("write: {e}"));
        let mut outcome = sample_outcome(0, Vec::new());
        outcome.run_dir = Some(dir.clone());
        let text = render_run_text(
            "run",
            &outcome,
            None,
            &["s3cr3t-tok-ABCDEFGH42".to_owned()],
            &[],
        );
        assert!(text.contains("raw:"), "{text}");
        assert!(text.contains("E       assert 3 == 4"), "{text}");
        assert!(
            text.contains("tests/test_x.py:12: AssertionError"),
            "{text}"
        );
        assert!(
            !text.contains("s3cr3t-tok-ABCDEFGH42"),
            "secret leaked: {text}"
        );
        assert!((3000..=4096).contains(&text.len()), "{} B", text.len());

        // A passing run never reads raw output.
        outcome.status = RunStatus::derive(DeriveInput {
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
        });
        outcome.warnings.push("heuristic_evidence".to_owned());
        let pass = render_run_text("run", &outcome, None, &[], &[]);
        assert!(!pass.contains("raw:"), "{pass}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn render_run_text_is_ultra_compact_on_clean_pass() {
        let mut outcome = sample_outcome(0, Vec::new());
        outcome.status = RunStatus::derive(DeriveInput {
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
        });
        outcome.result.totals = TestTotals {
            passed: 12,
            ..TestTotals::default()
        };
        let text = render_run_text("run", &outcome, None, &[], &[]);
        assert_eq!(text, "ok 12 passed (42ms)");
    }

    #[test]
    fn render_run_text_tags_flaky_group() {
        let diag = fasttest_core::Diagnostic {
            origin: fasttest_core::Origin::Test,
            kind: fasttest_core::DiagKind::TestFailure,
            test: None,
            error_type: Some("AssertionError".to_owned()),
            message: "assert 1 == 2".to_owned(),
            site: Some(fasttest_core::Site {
                file: "tests/test_a.py".to_owned(),
                line: 3,
                col: None,
                symbol: None,
            }),
            frames: Vec::new(),
            raw_span: None,
            evidence: fasttest_core::adapters::common::parsed_evidence(),
        };
        let mut outcome = sample_outcome(0, Vec::new());
        outcome.groups = fasttest_core::group_diagnostics(vec![diag], None, "pytest");
        let plain = render_run_text("run", &outcome, None, &[], &[]);
        assert!(!plain.contains(" flaky"), "{plain}");
        outcome.groups[0].is_flaky = true;
        let text = render_run_text("run", &outcome, None, &[], &[]);
        let line = text
            .lines()
            .find(|l| l.contains("tests/test_a.py:3"))
            .expect(&text);
        assert!(line.ends_with(" flaky"), "{text}");
    }

    fn py_diag(test: &str, msg: &str) -> fasttest_core::Diagnostic {
        fasttest_core::Diagnostic {
            origin: fasttest_core::Origin::Test,
            kind: fasttest_core::DiagKind::TestFailure,
            test: Some(fasttest_core::TestId {
                ecosystem: fasttest_core::Ecosystem::Python,
                file: "tests/test_a.py".to_owned(),
                suite: Vec::new(),
                name: test.to_owned(),
                params: String::new(),
            }),
            error_type: Some("TypeError".to_owned()),
            message: msg.to_owned(),
            site: Some(fasttest_core::Site {
                file: "pkg/core.py".to_owned(),
                line: 9,
                col: None,
                symbol: None,
            }),
            frames: Vec::new(),
            raw_span: None,
            evidence: fasttest_core::adapters::common::parsed_evidence(),
        }
    }

    #[test]
    fn render_run_text_collapses_cluster_and_shows_test_frame() {
        let mut outcome = sample_outcome(0, Vec::new());
        let diags = (0..12)
            .map(|i| {
                py_diag(
                    &format!("test_p{i}"),
                    &format!("tests/test_a.py:{}: in test_p{i}\npkg/core.py:9: TypeError\nE   TypeError: bad {i}", 20 + i),
                )
            })
            .collect();
        outcome.groups = fasttest_core::group_diagnostics(diags, None, "pytest");
        assert!(outcome.groups.len() > 1, "fixture needs distinct groups");
        let text = render_run_text("run", &outcome, None, &[], &[]);
        assert_eq!(text.matches("pkg/core.py:9").count(), 1, "{text}");
        assert!(text.contains("test: tests/test_a.py:20"), "{text}");
        assert!(
            text.contains(&format!(
                "+{} similar [test_p1, test_p2, test_p3]",
                outcome.groups.len() - 1
            )),
            "{text}"
        );
        assert!(!text.contains("more groups"), "{text}");
    }

    #[test]
    fn crash_args_reads_pytest_frame_locals() {
        let msg = "tests/t.py:3: \n_ _ _ _ _\npkg/a.py:9: in flow\n    x()\n_ _ _ _ _\n\nself = <A>\nchallenge = C(algorithm='MD5\"')\n\n    def f(self, challenge):\nE       KeyError: 'MD5\"'\n";
        assert_eq!(
            crash_args(msg).as_deref(),
            Some("challenge = C(algorithm='MD5\"')")
        );
        assert_eq!(crash_args("E   assert 1 == 2"), None);
    }

    #[test]
    fn quicktest_got_want_fit_in_details_and_detail_body() {
        let qt = "    url_test.go:253: \n        error:\n          values are not equal\n        comment:\n          [9] /test/\n        got:\n          \"/test\"\n        want:\n          \"/test/\"\n        stack:\n          x/url_test.go:253\n            <cannot parse source file>\n";
        let d = details_for_text(qt, "url_test.go:253:");
        assert!(d.iter().any(|l| l == "got: \"/test\""), "{d:?}");
        assert!(d.iter().any(|l| l == "want: \"/test/\""), "{d:?}");
        let body = body_for_detail(qt, "url_test.go:253:");
        assert!(body.iter().any(|l| l == "want: \"/test/\""), "{body:?}");
        assert!(body.iter().all(|l| !l.contains("cannot parse")), "{body:?}");
    }

    #[test]
    fn throw_helper_frame_also_names_its_caller() {
        // immer: `die()` throws for every error, so its frame says nothing
        // about which check failed; the caller one frame out does.
        let dir = std::env::temp_dir().join(format!("ft-render-throw-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap_or_else(|e| panic!("mkdir: {e}"));
        std::fs::write(
            dir.join("src/errors.ts"),
            "export function die(m) {\n\tthrow new Error(m)\n}\n",
        )
        .unwrap_or_else(|e| panic!("write: {e}"));
        std::fs::write(
            dir.join("src/produce.ts"),
            "if (ok(base)) {\n} else die(base)\n",
        )
        .unwrap_or_else(|e| panic!("write: {e}"));
        std::fs::write(dir.join("src/plain.ts"), "if (x) return 1\n")
            .unwrap_or_else(|e| panic!("write: {e}"));
        let mut c = SnippetCache::new(&dir);
        let msg = "Error: bad\n ❯ die src/errors.ts:2:8\n ❯ produce src/produce.ts:2:8\n ❯ __tests__/a.js:3:1";
        let (f, l) = causal_src_frame(&dir, &mut c, msg, "__tests__/a.js")
            .unwrap_or_else(|| panic!("no frame"));
        assert_eq!(f, "src/errors.ts:2");
        let caller = thrower_caller(&dir, &mut c, msg, "__tests__/a.js", l.as_deref());
        assert_eq!(
            caller,
            Some((
                "src/produce.ts:2".to_owned(),
                Some("} else die(base)".to_owned())
            ))
        );
        // A non-throw frame needs no caller line.
        let msg2 = "Error: bad\n ❯ src/plain.ts:1:1\n ❯ src/produce.ts:2:8";
        let (_, l2) = causal_src_frame(&dir, &mut c, msg2, "__tests__/a.js")
            .unwrap_or_else(|| panic!("no frame"));
        assert_eq!(
            thrower_caller(&dir, &mut c, msg2, "__tests__/a.js", l2.as_deref()),
            None
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_frame_code_shows_the_expected_raise() {
        let dir = std::env::temp_dir().join(format!("ft-render-tfc-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("tests")).unwrap_or_else(|e| panic!("mkdir: {e}"));
        std::fs::write(
            dir.join("tests/test_c.py"),
            "def test_x(url):\n    with pytest.raises((UnsupportedProtocol, LocalProtocolError)):\n        client.get(url)\n    client.close()\n",
        )
        .unwrap_or_else(|e| panic!("write: {e}"));
        let mut c = SnippetCache::new(&dir);
        assert_eq!(
            test_frame_code(&dir, &mut c, "tests/test_c.py:3").as_deref(),
            Some("with pytest.raises((UnsupportedProtocol, LocalProtocolError)): client.get(url)")
        );
        assert_eq!(
            test_frame_code(&dir, &mut c, "tests/test_c.py:4").as_deref(),
            Some("client.close()")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn go_bare_site_resolves_to_package_dir_and_names_the_subject() {
        let dir = std::env::temp_dir().join(format!("ft-render-gosubj-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("common/paths")).unwrap_or_else(|e| panic!("mkdir: {e}"));
        let w = |p: &str, s: &str| std::fs::write(dir.join(p), s).unwrap_or_else(|e| panic!("{e}"));
        w("go.mod", "module example.com/m\n\ngo 1.22\n");
        w(
            "common/paths/path.go",
            "package paths\n\nfunc (b bridge) Dir(in string) string { return in }\n\n// Dir docs\nfunc Dir(s string) string {\n\treturn s\n}\n",
        );
        w(
            "common/paths/path_test.go",
            "package paths\n\nfunc TestDir(t *testing.T) {\n\tc.Assert(Dir(\"/\"), qt.Equals, \"/\")\n}\n",
        );
        let mut d = py_diag("x", "got: \"\"\nwant: \"/\"");
        d.test = Some(fasttest_core::TestId {
            ecosystem: fasttest_core::Ecosystem::Go,
            file: String::new(),
            suite: vec!["example.com/m/common/paths".to_owned()],
            name: "TestDir/root".to_owned(),
            params: String::new(),
        });
        d.error_type = None;
        d.site = Some(fasttest_core::Site {
            file: "path_test.go".to_owned(),
            line: 4,
            col: None,
            symbol: None,
        });
        let mut outcome = sample_outcome(0, Vec::new());
        outcome.groups = fasttest_core::group_diagnostics(vec![d], None, "go");
        let text = render_run_text("run", &outcome, Some(&dir), &[], &[]);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(text.contains("common/paths/path_test.go:4"), "{text}");
        assert!(
            text.contains("> c.Assert(Dir(\"/\"), qt.Equals, \"/\")"),
            "{text}"
        );
        assert!(
            text.contains("subject: common/paths/path.go:6 | func Dir(s string) string"),
            "{text}"
        );
    }

    #[test]
    fn failures_page_folds_one_thrown_error_across_sites_but_not_assertions() {
        let thrown = "Error: [Immer] produce can only be called on things that are draftable. Got '[object Set]'";
        let g = |r: &str, site: &str, msg: &str| {
            serde_json::json!({"ref": r, "origin": "test", "kind": "test_failure",
                "count": 2, "site": site, "message": msg})
        };
        let mut result = ReadResult::new(serde_json::json!({
            "groups_total": 4, "page": 1, "page_size": 4,
            "groups": [
                g("a", "t/base.js:10", thrown),
                g("b", "t/base.js:20", thrown),
                g("c", "t/base.js:30", "AssertionError: expected false to be true // Object.is equality"),
                g("d", "t/base.js:40", "AssertionError: expected false to be true // Object.is equality"),
            ],
        }));
        result.run_id = None;
        let text = render_read_text("failures", &result);
        assert!(
            text.contains("x4 t/base.js:10 (+1 similar at 2 sites)"),
            "{text}"
        );
        assert!(!text.contains("\"b\""), "{text}");
        assert!(
            text.contains("t/base.js:30\n") && text.contains("t/base.js:40\n"),
            "{text}"
        );
    }

    #[test]
    fn else_branch_caller_names_its_guard_and_the_guard_callee_definition() {
        let dir = std::env::temp_dir().join(format!("ft-render-guard-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src/core")).unwrap_or_else(|e| panic!("mkdir: {e}"));
        std::fs::create_dir_all(dir.join("src/utils")).unwrap_or_else(|e| panic!("mkdir: {e}"));
        let w = |p: &str, s: &str| std::fs::write(dir.join(p), s).unwrap_or_else(|e| panic!("{e}"));
        w(
            "src/core/immer.ts",
            "function produce(base) {\n\tif (isDraftable(base)) {\n\t\treturn x\n\t} else if (y) {\n\t\treturn y\n\t} else die(1, base)\n}\n",
        );
        w(
            "src/utils/common.ts",
            "// helpers\nexport function isDraftable(value: any): boolean {\n\treturn false\n}\n",
        );
        let mut c = SnippetCache::new(&dir);
        let guard = else_guard(&dir, &mut c, "src/core/immer.ts:6");
        assert_eq!(
            guard,
            Some((
                "src/core/immer.ts:2".to_owned(),
                "if (isDraftable(base)) {".to_owned()
            ))
        );
        assert_eq!(
            else_guard(&dir, &mut c, "src/core/immer.ts:4"),
            None,
            "else-if is not a guard"
        );
        assert_eq!(
            else_guard(&dir, &mut c, "src/core/immer.ts:5"),
            None,
            "not an else"
        );
        let def = guard_callee_def(&dir, "src/core/immer.ts", "if (isDraftable(base)) {");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            def,
            Some((
                "src/utils/common.ts:2".to_owned(),
                "export function isDraftable(value: any): boolean".to_owned()
            ))
        );
    }

    #[test]
    fn mask_literals_keys_one_cause_with_different_values() {
        assert_eq!(
            mask_literals("KeyError: 'MD5\"'"),
            mask_literals("KeyError: 'SHA-256\"'")
        );
        assert_eq!(mask_literals("expected 4 to be 5"), "expected 0 to be 0");
        assert_ne!(
            mask_literals("KeyError: 'x'"),
            mask_literals("ValueError: 'x'")
        );
    }

    #[test]
    fn render_run_text_rolls_untyped_causes_up_and_lists_every_cause() {
        // Twelve causes, each hit by several untyped groups whose
        // headlines differ only in quoted values (pytest leaves
        // error_type empty). Every cause must be visible in one summary.
        let mut diags = Vec::new();
        for cause in 0..12u32 {
            for v in 0..4u32 {
                let mut d = py_diag(
                    &format!("test_c{cause}_v{v}"),
                    &format!("E   KeyError: 'value{v}'\ncause marker c{cause}"),
                );
                d.error_type = None;
                d.message = format!("E   Cause{cause}Error: 'value{v}'");
                d.site = Some(fasttest_core::Site {
                    file: format!("pkg/mod{cause}.py"),
                    line: 10 + cause,
                    col: None,
                    symbol: None,
                });
                diags.push(d);
            }
        }
        let mut outcome = sample_outcome(0, Vec::new());
        outcome.groups = fasttest_core::group_diagnostics(diags, None, "pytest");
        assert!(outcome.groups.len() >= 24, "fixture needs many groups");
        let text = render_run_text("run", &outcome, None, &[], &[]);
        assert!(text.len() <= 4096, "{}", text.len());
        for cause in 0..12 {
            assert!(
                text.contains(&format!("pkg/mod{cause}.py:{}", 10 + cause)),
                "cause {cause} missing:\n{text}"
            );
        }
        assert!(text.contains("more causes:"), "{text}");
        assert!(!text.contains("more groups"), "{text}");
    }

    #[test]
    fn passing_variants_names_the_params_and_configs_that_pass() {
        use fasttest_core::adapters::TestOutcomeRecord;
        let id = |suite: &[&str], name: &str, params: &str| fasttest_core::TestId {
            ecosystem: fasttest_core::Ecosystem::Python,
            file: "tests/test_a.py".to_owned(),
            suite: suite.iter().map(|s| (*s).to_owned()).collect(),
            name: name.to_owned(),
            params: params.to_owned(),
        };
        let rec = |t: fasttest_core::TestId, ok: bool| TestOutcomeRecord {
            test: t,
            outcome: if ok {
                fasttest_core::Outcome::Passed
            } else {
                fasttest_core::Outcome::Failed
            },
            duration_ms: None,
        };
        // httpx: only the no-host params fail.
        let outcomes = vec![
            rec(id(&[], "test_get_invalid_url", "no-host"), false),
            rec(id(&[], "test_get_invalid_url", "trio-no-host"), false),
            rec(id(&[], "test_get_invalid_url", "no-scheme"), true),
            rec(id(&[], "test_get_invalid_url", "invalid-scheme"), true),
            rec(id(&[], "test_other", "no-scheme"), true),
        ];
        let failing = id(&[], "test_get_invalid_url", "no-host");
        let (passing, pass, total) = passing_variants(&outcomes, &failing).unwrap();
        assert_eq!(passing, vec!["no-scheme", "invalid-scheme"]);
        assert_eq!((pass, total), (2, 4));
        // immer: one describe config of nine passes.
        let mut outcomes = Vec::new();
        for c in 0..9 {
            outcomes.push(rec(id(&[&format!("cfg{c}"), "arrays"], "pop", ""), c == 4));
            outcomes.push(rec(id(&[&format!("cfg{c}"), "maps"], "pop", ""), true));
        }
        let failing = id(&["cfg0", "arrays"], "pop", "");
        let (passing, pass, total) = passing_variants(&outcomes, &failing).unwrap();
        assert_eq!(passing, vec!["cfg4"]);
        assert_eq!((pass, total), (1, 9));
        // Other tests in the same suite are not variants.
        let outcomes = vec![
            rec(id(&["s"], "a", ""), false),
            rec(id(&["s"], "b", ""), true),
        ];
        assert!(passing_variants(&outcomes, &id(&["s"], "a", "")).is_none());
    }

    #[test]
    fn next_line_says_fix_the_top_cause_and_rerun_when_causes_are_many() {
        let diag = |cause: u32| {
            let mut d = py_diag(
                &format!("test_c{cause}"),
                &format!("E   Cause{cause}Error: x"),
            );
            d.site = Some(fasttest_core::Site {
                file: format!("pkg/mod{cause}.py"),
                line: 10,
                col: None,
                symbol: None,
            });
            d
        };
        let mut outcome = sample_outcome(0, Vec::new());
        outcome.groups = fasttest_core::group_diagnostics(vec![diag(0)], None, "pytest");
        let one = render_run_text("run", &outcome, None, &[], &[]);
        assert!(
            one.ends_with("next: fix the sites above, then `fasttest run`"),
            "{one}"
        );
        outcome.groups =
            fasttest_core::group_diagnostics((0..3).map(diag).collect(), None, "pytest");
        let many = render_run_text("run", &outcome, None, &[], &[]);
        assert!(
            many.contains("one bug often fails many groups")
                && many.contains("fix the top one and rerun"),
            "{many}"
        );
    }

    #[test]
    fn details_for_text_drops_pytest_and_testify_noise() {
        let py = "E   AssertionError: bad\nE   At index 1 diff: 'a' != 'b'\nE   Use -v to get more diff\n";
        assert_eq!(
            details_for_text(py, "AssertionError: bad"),
            vec!["At index 1 diff: 'a' != 'b'"]
        );
        let go = "path_test.go:74:\n\tError Trace:\t/tmp/repo/path_test.go:74\n\tError:\tNot equal:\n\texpected: \"/a/\"\n\tactual: \"/a\"\n";
        let details = details_for_text(go, "path_test.go:74:");
        assert!(details.iter().all(|l| !l.contains("Error Trace:")));
        assert!(details.iter().any(|l| l.contains("expected:")));
    }

    #[test]
    fn headline_for_text_prefers_pytest_e_line_and_rust_panic_reason() {
        let py = "def test_env_fault_guard() -> None:\n>       assert False, 'env fault'\nE       AssertionError: env fault\nE       assert '1' != '1'\nE        +  where '1' = os.environ.get('X')\n";
        assert_eq!(headline_for_text(py), "AssertionError: env fault");
        let go = "panic: runtime error: invalid memory address [recovered]\n\t[signal SIGSEGV: segmentation violation]\ngoroutine 350 [running]:\ntesting.tRunner.func1.2({0xb4ea20, 0xbebe20})\n\t/usr/lib/go/src/testing/testing.go:2123 +0x232\npanic({0xb4ea20?, 0xbebe20?})\n";
        assert_eq!(
            details_for_text(
                go,
                "panic: runtime error: invalid memory address [recovered]"
            ),
            vec!["\t[signal SIGSEGV: segmentation violation]"]
        );
        let snip =
            serde_json::json!({"start": 4, "highlight": 5, "lines": ["def f():", "    assert x"]});
        assert_eq!(
            snippet_for_text(&snip),
            "       4 | def f():\n  >    5 |     assert x\n"
        );
        assert_eq!(snippet_for_text(&serde_json::Value::Null), "");
        let dup = "mux_test.go:1941: Did not redirect\n    mux_test.go:1941: Did not redirect\n";
        assert!(details_for_text(dup, "mux_test.go:1941: Did not redirect").is_empty());
        assert_eq!(
            details_for_text(py, "AssertionError: env fault"),
            vec!["assert '1' != '1'", "+  where '1' = os.environ.get('X')"]
        );

        let rs = "thread 'memchr::tests::boom' (123) panicked at src/memchr.rs:909:9:\nassertion `left == right` failed: memchr fault\n  left: 2\n right: 3\n";
        assert_eq!(
            headline_for_text(rs),
            "memchr::tests::boom: assertion `left == right` failed: memchr fault"
        );
        assert_eq!(
            details_for_text(
                rs,
                "memchr::tests::boom: assertion `left == right` failed: memchr fault"
            ),
            vec!["  left: 2", " right: 3"]
        );
    }
}
