//! JSON envelope rendering through the exact-byte budget
//! (ADR-015): the summary never exceeds `summary_max_bytes`, with
//! counts conserved (`shown + truncated == totals`).

use std::path::{Path, PathBuf};

use fasttest_core::{
    AmbGroup, BudgetGroupInput, Snippet, Truncated, apply_budget, confine_path, extract_snippet,
};
use fasttest_store::format_group_ref;

use crate::service::RunOutcome;

fn snippet_for(root: &Path, group: &AmbGroup) -> Option<Snippet> {
    let site = group.group.representative.site.as_ref()?;
    if site.file.is_empty() || site.line == 0 {
        return None;
    }
    let joined: PathBuf = if Path::new(&site.file).is_absolute() {
        PathBuf::from(&site.file)
    } else {
        root.join(&site.file)
    };
    let confined = confine_path(root, &joined).ok()?;
    let bytes = std::fs::read(confined).ok()?;
    extract_snippet(&bytes, site.line).ok()
}

fn test_label(test: &fasttest_core::TestId) -> String {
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

fn group_inputs(outcome: &RunOutcome, root: &Path) -> Vec<BudgetGroupInput> {
    outcome
        .groups
        .iter()
        .map(|g| {
            let rep = &g.group.representative;
            let mut tests = Vec::new();
            for occ in &g.occurrences {
                if let Some(t) = &occ.test {
                    tests.push(test_label(t));
                }
            }
            BudgetGroupInput {
                reference: format_group_ref(&outcome.run_id, g.group.fp_strict.as_str()),
                origin: rep.origin,
                kind: rep.kind,
                error_type: rep.error_type.clone(),
                count: g.group.count,
                is_new: g.is_new,
                is_flaky: g.is_flaky,
                message: rep.message.clone(),
                site: rep.site.as_ref().map(|s| format!("{}:{}", s.file, s.line)),
                tests,
                snippet: snippet_for(root, g),
                cluster_id: g.group.fp_stable.as_str().chars().take(12).collect(),
                cluster_size: g.group.cluster_size,
            }
        })
        .collect()
}

fn value<T: serde::Serialize>(v: &T) -> serde_json::Value {
    serde_json::to_value(v).unwrap_or(serde_json::Value::Null)
}

/// Render the CONTRACTS §2 run envelope as JSON text (≤ budget).
pub fn render_json(outcome: &RunOutcome, root: &Path, summary_max: usize, command: &str) -> String {
    let inputs = group_inputs(outcome, root);
    let groups_total = inputs.len();
    let status = &outcome.status;
    let verdict = value(&status.verdict());
    let framework = value(&outcome.framework);
    let invocation = value(&outcome.invocation);
    let evidence = value(&outcome.result.min_evidence);
    let totals = &outcome.result.totals;
    let run_id = outcome.run_id.as_str().to_owned();
    let diagnostics_total = outcome.result.diagnostics.len();
    let warnings = outcome.warnings.clone();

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
                    "scope": {"kind": value(&status.scope_kind())},
                    "verified": status.verified(),
                    "exit_code": status.exit_code(),
                },
                "data": {
                    "framework": framework,
                    "invocation": invocation,
                    "duration_ms": outcome.duration_ms,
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
            "scope": {"kind": value(&status.scope_kind())},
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
        "warnings": outcome.warnings,
        "next": [{"command": "failures", "args": {"run_id": outcome.run_id.as_str()}}],
    });
    serde_json::to_string(&env).unwrap_or_default()
}
