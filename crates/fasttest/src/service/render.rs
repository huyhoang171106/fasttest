//! JSON envelope rendering through the exact-byte budget
//! (ADR-015): the summary never exceeds `summary_max_bytes`, with
//! counts conserved (`shown + truncated == totals`).

use std::path::{Path, PathBuf};

use fasttest_core::{
    AmbGroup, BudgetGroupInput, Snippet, Truncated, apply_budget, confine_path, extract_snippet,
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
                is_regression: g.is_regression,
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

/// Warning codes as CONTRACTS §2 objects (`{"code": ...}`). A
/// `store_recovered` warning additionally carries `ids`, the runs
/// recovery marked `abandoned` (VAL-STORE-003); every other code
/// stays `{"code": ...}`.
pub(crate) fn warning_objects(
    warnings: &[String],
    recovered: &[fasttest_core::RunId],
) -> Vec<serde_json::Value> {
    warnings
        .iter()
        .map(|w| {
            if w == "store_recovered" && !recovered.is_empty() {
                serde_json::json!({
                    "code": w,
                    "ids": recovered.iter().map(|id| id.as_str()).collect::<Vec<_>>(),
                })
            } else {
                serde_json::json!({"code": w})
            }
        })
        .collect()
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
    let warnings = warning_objects(&outcome.warnings, &outcome.recovered_runs);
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
        "warnings": warning_objects(&outcome.warnings, &outcome.recovered_runs),
        "next": [{"command": "failures", "args": {"run_id": outcome.run_id.as_str()}}],
    });
    let mut env = env;
    if let Some(limit) = raw_limit_value(outcome) {
        env["data"]["raw"]["limit"] = limit;
    }
    if !outcome.strategy_phases.is_empty() {
        env["data"]["strategy"] = serde_json::json!({
            "phases": outcome.strategy_phases,
        });
    }
    serde_json::to_string(&env).unwrap_or_default()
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
            if let Some(groups) = data["groups"].as_array() {
                for g in groups {
                    out.push_str(&format!(
                        "  {} {:?} {:?} x{} {}\n    {}\n",
                        g["ref"].as_str().unwrap_or_default(),
                        g["origin"].as_str().unwrap_or_default(),
                        g["kind"].as_str().unwrap_or_default(),
                        g["count"],
                        g["site"].as_str().unwrap_or_default(),
                        g["message"]
                            .as_str()
                            .unwrap_or_default()
                            .lines()
                            .next()
                            .unwrap_or_default(),
                    ));
                }
            }
        }
        "detail" => {
            out.push_str(&format!(
                "{} total {} (offset {})\n",
                data["ref"].as_str().unwrap_or_default(),
                data["total"],
                data["offset"],
            ));
            if let Some(occs) = data["occurrences"].as_array() {
                for occ in occs {
                    out.push_str(&format!(
                        "  {}\n",
                        occ["test"].as_str().unwrap_or("(no test)")
                    ));
                }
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

/// Text rendering of a run outcome (CLI text mode and MCP
/// `content[0].text`). Moved verbatim from `cli` in P2; the derived
/// strings are redacted + sanitized like the JSON path (T3/ADR-022),
/// so text mode never leaks what `--json` hides.
pub fn render_run_text(
    command: &str,
    outcome: &RunOutcome,
    secrets: &[String],
    patterns: &[&str],
) -> String {
    let verdict = outcome.status.verdict();
    let mut out = String::new();
    let argv: Vec<String> = outcome
        .argv
        .iter()
        .map(|a| derived_text(a, secrets, patterns))
        .collect();
    out.push_str(&format!("argv: {}\n", argv.join(" ")));
    out.push_str(&format!(
        "{} {} (run {}, exit {})\n",
        command,
        serde_json::to_string(&verdict).unwrap_or_default(),
        outcome.run_id.as_str(),
        outcome.status.exit_code(),
    ));
    for g in &outcome.groups {
        let rep = &g.group.representative;
        let site = rep
            .site
            .as_ref()
            .map(|s| derived_text(&format!("{}:{}", s.file, s.line), secrets, patterns))
            .unwrap_or_default();
        out.push_str(&format!(
            "  {:?} {:?} x{} {} {}\n",
            rep.origin,
            rep.kind,
            g.group.count,
            site,
            g.group.fp_strict.as_str()
        ));
        out.push_str(&format!(
            "    {}\n",
            derived_text(
                rep.message.lines().next().unwrap_or_default(),
                secrets,
                patterns
            )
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
    out.trim_end().to_owned()
}
