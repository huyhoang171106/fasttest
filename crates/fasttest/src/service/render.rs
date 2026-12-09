//! JSON envelope rendering through the exact-byte budget
//! (ADR-015): the summary never exceeds `summary_max_bytes`, with
//! counts conserved (`shown + truncated == totals`).

use std::path::{Path, PathBuf};

use fasttest_core::{
    AmbGroup, BudgetGroupInput, Snippet, Truncated, apply_budget, confine_path, extract_snippet,
};
use fasttest_store::format_group_ref;

use crate::service::RunOutcome;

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

fn snippet_for(root: &Path, group: &AmbGroup) -> Option<Snippet> {
    let site = group.group.representative.site.as_ref()?;
    snippet_for_site(root, &site.file, site.line)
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
            let snippet = snippet_for(root, g).map(|mut s| {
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
                message: derived_text(&rep.message, secrets, patterns),
                site: rep
                    .site
                    .as_ref()
                    .map(|s| derived_text(&format!("{}:{}", s.file, s.line), secrets, patterns)),
                tests,
                snippet,
                cluster_id: g.group.fp_stable.as_str().chars().take(12).collect(),
                cluster_size: g.group.cluster_size,
            }
        })
        .collect()
}

/// Warning codes as CONTRACTS §2 objects (`{"code": ...}`).
pub(crate) fn warning_objects(warnings: &[String]) -> Vec<serde_json::Value> {
    warnings
        .iter()
        .map(|w| serde_json::json!({"code": w}))
        .collect()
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
    let warnings = warning_objects(&outcome.warnings);
    let scope = value(&outcome.scope);

    let mut build =
        |groups: &[fasttest_core::SummaryGroupView], truncated: &Truncated| -> Vec<u8> {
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
                        "flaky": 0, "xfailed": totals.xfailed, "xpassed": totals.xpassed,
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
            serde_json::to_vec(&env).unwrap_or_default()
        };

    match apply_budget(inputs, summary_max, &mut build) {
        Ok(budgeted) => {
            // Re-render with the budgeted views: identical bytes to
            // the measurement closure's final call (same inputs).
            let bytes = build(&budgeted.groups, &budgeted.truncated);
            debug_assert!(bytes.len() <= summary_max);
            String::from_utf8_lossy(&bytes).into_owned()
        }
        Err(_) => render_minimal(outcome, command),
    }
}

fn render_minimal(outcome: &RunOutcome, command: &str) -> String {
    let status = &outcome.status;
    let env = serde_json::json!({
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
            "diagnostics_total": outcome.result.diagnostics.len(),
            "groups_total": outcome.groups.len(),
            "groups_shown": 0,
            "groups": [],
            "truncated": {"groups": outcome.groups.len(), "tests": 0},
            "raw": {"stdout_bytes": outcome.stdout_bytes, "stderr_bytes": outcome.stderr_bytes, "retained": true},
        },
        "warnings": warning_objects(&outcome.warnings),
        "next": [{"command": "failures", "args": {"run_id": outcome.run_id.as_str()}}],
    });
    serde_json::to_string(&env).unwrap_or_default()
}
