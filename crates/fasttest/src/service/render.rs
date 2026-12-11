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
        let canon_root = self.canon_root.as_ref()?;
        let bytes = if let Some(cached) = self.files.get(file) {
            cached.as_ref()?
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
        extract_snippet(bytes, line).ok()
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
fn headline_for_text(msg: &str) -> String {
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
    let is_test_path = |p: &str| {
        let low = p.to_ascii_lowercase();
        low.starts_with("tests/")
            || low.starts_with("test/")
            || low.contains("/tests/")
            || low.contains("/test/")
            || low.ends_with("_test.go")
            || low.contains(".test.")
            || low.contains(".spec.")
            || Path::new(&low)
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("test_") || n == "conftest.py")
    };
    for line in msg.lines() {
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
                return Some((format!("{file}:{line_no}"), src_line));
            }
        }
    }
    None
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
    let mut seen: Vec<&str> = vec![headline.trim()];
    let candidates: Vec<&str> = candidates
        .into_iter()
        .filter(|l| {
            let t = l.trim();
            let fresh = !seen.contains(&t);
            seen.push(t);
            fresh
        })
        .collect();
    candidates.into_iter().take(MAX_LINES).map(cap).collect()
}

/// One trailing line telling an agent what a non-zero exit means and
/// the exact next command. Exit 7 is a pass that is not full-suite
/// verified; agents read any non-zero exit as a crash without it.
fn next_for_text(outcome: &RunOutcome) -> Option<String> {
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
        Verdict::Failed if !outcome.groups.is_empty() => Some(
            if outcome.duration_ms < 15_000 {
                "next: fix the sites above, then `fasttest run`"
            } else {
                "next: fix the sites above, `fasttest rerun` (failed tests only), then `fasttest run`"
            }
            .to_owned(),
        ),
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
        return match next_for_text(outcome) {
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
    // Test groups with one site, kind and error type (one cause hit
    // by many params/tests) render once, so the slots go to distinct
    // causes. Presentation only: groups and fingerprints stay
    // distinct (ADR-006). Rank order is kept.
    let same_cause = |a: &fasttest_core::AmbGroup, b: &fasttest_core::AmbGroup| {
        let (x, y) = (&a.group.representative, &b.group.representative);
        // Only tests with a typed error: untyped build/lint lines at
        // one site are often distinct errors.
        x.site.is_some()
            && x.error_type.is_some()
            && x.test.is_some()
            && y.test.is_some()
            && x.origin == y.origin
            && x.kind == y.kind
            && x.error_type == y.error_type
            && x.site.as_ref().map(|s| (&s.file, s.line))
                == y.site.as_ref().map(|s| (&s.file, s.line))
    };
    let mut clusters: Vec<Vec<&fasttest_core::AmbGroup>> = Vec::new();
    for g in &outcome.groups {
        match clusters.iter_mut().find(|c| same_cause(c[0], g)) {
            Some(c) => c.push(g),
            None => clusters.push(vec![g]),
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
    for (ci, members) in clusters.iter().take(max_groups).enumerate() {
        let g = members[0];
        shown_groups += members.len();
        let rep = &g.group.representative;
        let site = rep
            .site
            .as_ref()
            .map(|s| derived_text(&format!("{}:{}", s.file, s.line), secrets, patterns))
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
            if let Some(snip) = c.snippet_for_site(r, &s.file, s.line) {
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
            }
        }
        if let Some(frame) = rep
            .test
            .as_ref()
            .zip(rep.site.as_ref())
            .and_then(|(t, s)| test_frame(&rep.message, &t.file, &s.file))
        {
            out.push_str(&format!(
                "    test: {}\n",
                derived_text(&frame, secrets, patterns)
            ));
        }
        let headline = headline_for_text(&rep.message);
        out.push_str(&format!(
            "    {}\n",
            derived_text(&headline, secrets, patterns)
        ));
        for detail in details_for_text(&rep.message, &headline) {
            out.push_str(&format!(
                "      {}\n",
                derived_text(&detail, secrets, patterns)
            ));
        }
        if members.len() > 1 {
            const MAX_SIMILAR_LABELS: usize = 3;
            let labels: Vec<String> = members[1..]
                .iter()
                .filter_map(|m| m.occurrences.iter().find_map(|o| o.test.as_ref()))
                .take(MAX_SIMILAR_LABELS)
                .map(|t| derived_text(&test_label(t), secrets, patterns))
                .collect();
            let tail = if labels.is_empty() {
                String::new()
            } else {
                format!(" [{}]", labels.join(", "))
            };
            out.push_str(&format!("    +{} similar{}\n", members.len() - 1, tail));
        }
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
        && let Some(next) = next_for_text(outcome)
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
