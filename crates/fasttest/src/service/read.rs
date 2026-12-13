//! Read-side service queries behind the CONTRACTS §1 read and
//! lifecycle commands. Front ends (CLI and MCP) render the
//! envelope; this module owns resolution, pagination, redaction,
//! store-backed history/flaky (ADR-011), and retention GC.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use fasttest_core::{Outcome, RunId, RunStatus, Scope, TestId, truncate_bytes};
use fasttest_store::layout::now_ms;
use fasttest_store::{
    MetaStatus, RunMeta, StateDirRequest, Store, format_group_ref, prepare_state_dir,
    resolve_state_dir_from_env,
};

use super::render::{snippet_for_site, test_label};
use super::{
    RunOutcome, RunRequest, ServiceError, apply_spec_overrides, execute_core, explicit_state_dir,
    open_writer_store, tree_hash_of,
};
use crate::adapters::{Detection, ManifestSnapshot, PlanReq, by_framework};
use crate::config::{self, Config, TrustStatus};

/// Result of a read/lifecycle query, ready for envelope rendering.
#[derive(Debug, Clone)]
pub struct ReadResult {
    /// Command-specific `data` object.
    pub data: serde_json::Value,
    /// Run the result is tied to, when any.
    pub run_id: Option<RunId>,
    /// Terminal status when tied to a run.
    pub status: Option<RunStatus>,
    /// Lifecycle phase: `done` | `running` | `abandoned`.
    pub phase: String,
    /// Warning codes.
    pub warnings: Vec<String>,
    /// Runs marked `abandoned` when this command opened the writer
    /// store (VAL-STORE-003). Rendered as the `ids` of a
    /// `store_recovered` warning object; empty when nothing was
    /// recovered.
    pub recovered_runs: Vec<RunId>,
    /// Process exit code for this command.
    pub exit_code: u8,
    /// Exact payload bytes for text-mode `raw` output.
    pub payload_bytes: Option<Vec<u8>>,
    /// Full `status` object override (e.g. `status` command, whose
    /// envelope exit differs from any run's derived exit).
    pub status_value: Option<serde_json::Value>,
    /// `next[]` hints (command objects).
    pub next: Vec<serde_json::Value>,
    /// Scope payload when tied to a run (envelope `status.scope`).
    pub scope: Option<Scope>,
}

impl ReadResult {
    pub(crate) fn new(data: serde_json::Value) -> Self {
        Self {
            data,
            run_id: None,
            status: None,
            phase: "done".to_owned(),
            warnings: Vec::new(),
            recovered_runs: Vec::new(),
            exit_code: 0,
            payload_bytes: None,
            status_value: None,
            next: Vec::new(),
            scope: None,
        }
    }
}

fn patterns(cfg: &Config) -> Vec<&str> {
    cfg.redact_extra_patterns
        .iter()
        .map(String::as_str)
        .collect()
}

/// Copy of `cfg` whose `redact_extra_patterns` are `patterns`.
fn with_patterns(cfg: &Config, patterns: Vec<String>) -> Config {
    let mut out = cfg.clone();
    out.redact_extra_patterns = patterns;
    out
}

/// Configured patterns plus the ones the producing run recorded.
/// A reader in a later session does not necessarily carry the
/// producing `[redact] extra_patterns` (env or file), so stored text
/// alone is not enough for surfaces that re-read raw bytes or fresh
/// snippet source (T3/VAL-SEC-003).
pub(crate) fn patterns_for_run(dir: &Path, run_id: &RunId, cfg: &Config) -> Vec<String> {
    let mut out = cfg.redact_extra_patterns.clone();
    if let Some(recorded) = fasttest_store::read_run_secrets(dir, run_id) {
        for pattern in recorded.patterns {
            if !out.contains(&pattern) {
                out.push(pattern);
            }
        }
    }
    out
}

/// Union of every retained run's recorded patterns (aggregated
/// surfaces span many runs), paired with the running config.
pub(crate) fn patterns_for_dir(dir: &Path, cfg: &Config) -> Vec<String> {
    let mut out = cfg.redact_extra_patterns.clone();
    for meta in load_metas(dir) {
        if let Some(recorded) = fasttest_store::read_run_secrets(dir, &meta.run_id) {
            for pattern in recorded.patterns {
                if !out.contains(&pattern) {
                    out.push(pattern);
                }
            }
        }
    }
    out
}

/// Attach this open's abandoned-run recovery to a read envelope
/// (VAL-STORE-003): a writer command that reclaimed stale runs
/// carries the `store_recovered` warning with their ids.
fn attach_recovery(result: &mut ReadResult, store: &Store) {
    result.recovered_runs = super::recovery_warning(store, &mut result.warnings);
}

/// Reader-env secrets plus the values the producing run recorded.
/// Redaction must be self-contained (T3/VAL-SEC-003): when a reader
/// runs in a later session without the producing variables, only the
/// per-run record can redact its stored surfaces.
pub(crate) fn secrets_for_run(dir: &Path, run_id: &RunId, reader: &[String]) -> Vec<String> {
    match fasttest_store::read_run_secrets(dir, run_id) {
        Some(recorded) => super::redact::merge(reader, &recorded.secrets),
        None => reader.to_vec(),
    }
}

/// Union of every retained run's recorded secrets (history and
/// flaky span many runs). Fail-closed: a value recorded by any run
/// is redacted on those aggregated surfaces.
pub(crate) fn secrets_for_dir(dir: &Path, reader: &[String]) -> Vec<String> {
    let mut out = reader.to_vec();
    for meta in load_metas(dir) {
        if let Some(recorded) = fasttest_store::read_run_secrets(dir, &meta.run_id) {
            out = super::redact::merge(&out, &recorded.secrets);
        }
    }
    out
}

/// Redact (T3) then sanitize (ADR-022) one derived string. Every
/// derived string reaching a read surface (message, site, tests,
/// error_type, frame file/func, params, fingerprint inputs) goes
/// through here or [`redact_value`].
fn redact_text(text: &str, cfg: &Config, secrets: &[String]) -> String {
    fasttest_core::sanitize(&fasttest_core::redact_text(text, secrets, &patterns(cfg)))
}

/// Recursively redact+sanitize every string in a JSON value
/// (fp inputs, T3/ADR-022), keys included.
fn redact_value(value: &serde_json::Value, cfg: &Config, secrets: &[String]) -> serde_json::Value {
    match value {
        serde_json::Value::String(s) => serde_json::Value::String(redact_text(s, cfg, secrets)),
        serde_json::Value::Array(items) => serde_json::Value::Array(
            items
                .iter()
                .map(|v| redact_value(v, cfg, secrets))
                .collect(),
        ),
        serde_json::Value::Object(map) => serde_json::Value::Object(
            map.iter()
                .map(|(k, v)| (redact_text(k, cfg, secrets), redact_value(v, cfg, secrets)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Resolve the state dir for `root` without creating it.
pub(crate) fn resolve_dir(
    root: &Path,
    state_dir: Option<PathBuf>,
) -> Result<PathBuf, ServiceError> {
    let canonical = std::fs::canonicalize(root).map_err(|e| {
        ServiceError::usage(
            "root_not_found",
            format!("root {}: {e}", root.display()),
            "run from inside the repository or pass --root <dir>",
        )
    })?;
    let resolved = resolve_state_dir_from_env(&canonical, explicit_state_dir(state_dir))?;
    Ok(resolved.dir)
}

/// Open the store read-only when a DB already exists; `None` when
/// the workspace has no state yet (callers map that to
/// `run_not_found` or an empty result).
fn open_reader_if_db(dir: &Path) -> Result<Option<Store>, ServiceError> {
    if !dir.join("state.db").is_file() {
        return Ok(None);
    }
    Ok(Some(Store::open_reader(dir)?))
}

fn require_store(
    root: &Path,
    state_dir: Option<PathBuf>,
) -> Result<(PathBuf, Store), ServiceError> {
    let dir = resolve_dir(root, state_dir)?;
    match open_reader_if_db(&dir)? {
        Some(store) => Ok((dir, store)),
        None => Err(ServiceError::usage(
            "run_not_found",
            "no runs recorded for this workspace yet",
            "fasttest run --json --runner <fw> records the first run",
        )),
    }
}

/// All parsed `meta.json` records under `dir`, oldest first.
pub fn load_metas(dir: &Path) -> Vec<RunMeta> {
    let runs = dir.join("runs");
    let mut metas = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&runs) {
        for entry in entries.flatten() {
            let meta_path = entry.path().join("meta.json");
            if let Ok(bytes) = std::fs::read(&meta_path)
                && let Ok(meta) = RunMeta::from_json(&bytes)
            {
                metas.push(meta);
            }
        }
    }
    metas.sort_by_key(|m| (m.started_at, m.run_id.as_str().to_owned()));
    metas
}

fn meta_phase_status(meta: &RunMeta) -> (String, Option<RunStatus>) {
    match &meta.status {
        MetaStatus::Running => ("running".to_owned(), None),
        MetaStatus::Abandoned => ("abandoned".to_owned(), None),
        MetaStatus::Done { derive_input, .. } => (
            "done".to_owned(),
            Some(RunStatus::derive(derive_input.clone())),
        ),
    }
}

/// CONTRACTS §2 `status` object for a [`ReadResult`]: explicit
/// override wins, then the tied run's derived status, else a plain
/// done marker carrying the process exit.
pub fn envelope_status(result: &ReadResult) -> serde_json::Value {
    if let Some(value) = &result.status_value {
        return value.clone();
    }
    if let Some(status) = &result.status {
        let scope = result
            .scope
            .as_ref()
            .map_or_else(|| serde_json::json!({"kind": status.scope_kind()}), value);
        return serde_json::json!({
            "phase": result.phase,
            "verdict": status.verdict(),
            "scope": scope,
            "verified": status.verified(),
            "exit_code": status.exit_code(),
        });
    }
    serde_json::json!({
        "phase": result.phase,
        "verified": false,
        "exit_code": result.exit_code,
    })
}

fn value<T: serde::Serialize>(v: &T) -> serde_json::Value {
    serde_json::to_value(v).unwrap_or(serde_json::Value::Null)
}

/// Whether `fp_stable` appears in any run started before `run_id`'s
/// (the P1 `new` annotation; P6 owns the full semantics).
pub(crate) fn seen_before(metas: &[RunMeta], meta: &RunMeta, fp_stable: &str) -> bool {
    metas.iter().any(|other| {
        other.run_id != meta.run_id
            && other.started_at < meta.started_at
            && other
                .groups
                .iter()
                .any(|g| g.group.fp_stable.as_str() == fp_stable)
    })
}

/// `s` cut to its last `max` chars with a leading `…`.
fn tail_chars(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_owned();
    }
    format!("…{}", s.chars().skip(n - (max - 1)).collect::<String>())
}

fn group_view(
    meta: &RunMeta,
    group: &fasttest_store::MetaGroup,
    metas: &[RunMeta],
    store: &Store,
    root: &Path,
    cfg: &Config,
    secrets: &[String],
) -> serde_json::Value {
    let rep = &group.group.representative;
    let occ_tests: Vec<&TestId> = meta
        .occurrences
        .iter()
        .filter(|o| o.fp_strict == group.group.fp_strict.as_str())
        .filter_map(|o| o.test.as_ref())
        .collect();
    // ADR-036: the index keeps the meaningful tail of long labels
    // (vitest describe chains run past 200 chars and cut a page to 3
    // groups); `detail` carries the full label.
    let mut tests: Vec<String> = occ_tests
        .iter()
        .take(5)
        .map(|t| redact_text(&tail_chars(&test_label(t), 100), cfg, secrets))
        .collect();
    let hidden = occ_tests.len().saturating_sub(tests.len());
    if hidden > 0 {
        tests.push(format!("+{hidden}"));
    }
    // ADR-011 annotations from the store (includes pruned runs'
    // group rows; falls back to the meta scan when the store
    // query fails). `new` comes from `history::is_new_group` — the
    // same definition the run summary uses, so the two surfaces can
    // never disagree (VAL-DISTILL-006).
    let is_new = super::history::is_new_group(store, &meta.run_id, group.group.fp_stable.as_str())
        .unwrap_or_else(|_| !seen_before(metas, meta, group.group.fp_stable.as_str()));
    let mut is_flaky = false;
    let mut is_regression = false;
    for test in &occ_tests {
        if super::history::is_flaky_test_at(store, test, &meta.run_id).unwrap_or(false) {
            is_flaky = true;
        }
        if super::history::is_regression_test(store, root, &meta.run_id, test).unwrap_or(false) {
            is_regression = true;
        }
    }
    serde_json::json!({
        "ref": format_group_ref(&meta.run_id, group.group.fp_strict.as_str()),
        "origin": value(&rep.origin),
        "kind": value(&rep.kind),
        "count": group.group.count,
        "new": is_new,
        "flaky": is_flaky,
        "regression": is_regression,
        "error_type": rep.error_type.as_ref().map(|e| redact_text(e, cfg, secrets)),
        // ADR-035: the list is an index. One headline per group (pytest's
        // `E` line, not the leading source dump) and no snippet, so a
        // page holds many groups; `detail` carries the full message and
        // the snippet.
        "message": redact_text(
            truncate_bytes(&super::render::headline_for_text(&rep.message), 300),
            cfg,
            secrets
        ),
        "site": rep
            .site
            .as_ref()
            .map(|s| redact_text(&format!("{}:{}", s.file, s.line), cfg, secrets)),
        "tests": tests,
        "snippet": serde_json::Value::Null,
        // Presentation cluster id over the ClusterKey (CONTRACTS §2):
        // parametrized siblings share one cluster and must render the
        // same id even though their `fp_stable` differs.
        "cluster_id": fasttest_core::cluster_id(&group.group.cluster),
        "cluster_size": group.group.cluster_size,
    })
}

/// Snippet object for `detail`/group views: the stored snippet plus
/// `changed_since_run` (current file content differs), falling back
/// to a freshly extracted snippet when none was stored. Stored
/// snippet lines are redacted at record time (T3), so the freshly
/// read lines are redacted before the comparison as well — otherwise
/// source that merely contains a secret would read as edited.
fn snippet_value(
    meta: &RunMeta,
    group: &fasttest_store::MetaGroup,
    cfg: &Config,
    secrets: &[String],
) -> serde_json::Value {
    let rep = &group.group.representative;
    let current = rep.site.as_ref().and_then(|site| {
        snippet_for_site(Path::new(&meta.cwd), &site.file, site.line)
            .and_then(|s| serde_json::to_value(&s).ok())
            .map(|v| redact_value(&v, cfg, secrets))
    });
    let base = group.snippet.clone().or(current.clone());
    let Some(serde_json::Value::Object(mut snippet)) = base else {
        return serde_json::Value::Null;
    };
    let changed = match (&group.snippet, &current) {
        (Some(stored), Some(now)) => stored.get("lines") != now.get("lines"),
        // Stored snippet but no readable current region: the file was
        // deleted, shortened below the highlight line, or moved
        // outside the root. Core `render_snippet` treats a missing
        // current source as changed; rendering `false` here was the
        // VAL-DISTILL-011 defect.
        (Some(_), None) => true,
        _ => false,
    };
    snippet.insert(
        "changed_since_run".to_owned(),
        serde_json::Value::Bool(changed),
    );
    // Normalize core Snippet keys to the contract SnippetView shape
    // ({start, lines, highlight}) used by the summary envelope.
    if let Some(start) = snippet.remove("start_line") {
        snippet.insert("start".to_owned(), start);
    }
    if let Some(highlight) = snippet.remove("highlight_line") {
        snippet.insert("highlight".to_owned(), highlight);
    }
    snippet.remove("sha256");
    if let Some(lines) = snippet.get_mut("lines").and_then(|v| v.as_array_mut()) {
        for line in lines.iter_mut() {
            if let Some(s) = line.as_str().map(ToOwned::to_owned) {
                *line = serde_json::Value::String(redact_text(&s, cfg, secrets));
            }
        }
    }
    serde_json::Value::Object(snippet)
}

/// Resolve a run reference against the workspace store.
fn resolve_run(
    root: &Path,
    state_dir: Option<PathBuf>,
    reference: &str,
) -> Result<(PathBuf, Store, RunId), ServiceError> {
    let (dir, store) = require_store(root, state_dir)?;
    let run_id = store.resolve_run_ref(reference)?;
    Ok((dir, store, run_id))
}

/// `failures [<run>|last] [--page N]` (1-based pages).
pub fn failures(
    root: &Path,
    state_dir: Option<PathBuf>,
    reference: Option<&str>,
    page: usize,
    cfg: &Config,
    secrets: &[String],
) -> Result<ReadResult, ServiceError> {
    if page == 0 {
        return Err(ServiceError::usage(
            "usage",
            "page numbering is 1-based",
            "pass --page 1 for the first page",
        ));
    }
    let (dir, store, run_id) = resolve_run(root, state_dir, reference.unwrap_or("last"))?;
    let reference_id = run_id.clone();
    // Redaction must include the producing run's recorded secrets and
    // patterns: this reader may be a different session (VAL-SEC-003).
    let secrets = &secrets_for_run(&dir, &run_id, secrets);
    let cfg_owned = with_patterns(cfg, patterns_for_run(&dir, &run_id, cfg));
    let cfg = &cfg_owned;
    let meta = store.meta(&run_id)?;
    let metas = load_metas(&dir);
    let budget = cfg.summary_max_bytes.max(1024);
    let (views, phase, status, run_scope) = match &meta {
        Some(meta) => {
            let mut sorted: Vec<&fasttest_store::MetaGroup> = meta.groups.iter().collect();
            sorted.sort_by_key(|g| g.rank);
            let views: Vec<serde_json::Value> = sorted
                .iter()
                .map(|g| group_view(meta, g, &metas, &store, root, cfg, secrets))
                .collect();
            let (phase, status) = meta_phase_status(meta);
            (views, phase, status, Some(meta.scope.clone()))
        }
        None => {
            // DB-only fallback (meta lost): rank-ordered rows without
            // test labels/snippet history.
            let rows = store.groups(&run_id)?;
            let views: Vec<serde_json::Value> = rows
                .iter()
                .map(|r| {
                    serde_json::json!({
                        "ref": format_group_ref(&run_id, &r.fp_strict),
                        "origin": value(&r.origin),
                        "kind": value(&r.kind),
                        "count": r.count,
                        "new": !store
                            .seen_fp_stable_before(&r.fp_stable, &run_id)
                            .unwrap_or(false),
                        "flaky": false,
                        "regression": false,
                        "error_type": r.error_type.as_ref().map(|e| redact_text(e, cfg, secrets)),
                        "message": redact_text(truncate_bytes(&r.message, 1024), cfg, secrets),
                        "site": r.file.as_ref().map(|f| {
                            redact_text(
                                &match r.line {
                                    Some(line) => format!("{f}:{line}"),
                                    None => f.clone(),
                                },
                                cfg,
                                secrets,
                            )
                        }),
                        "tests": [],
                        "snippet": serde_json::Value::Null,
                        "cluster_id": fasttest_core::cluster_id(&r.cluster),
                        "cluster_size": r.cluster_size,
                    })
                })
                .collect();
            (
                views,
                "done".to_owned(),
                None,
                store.run_row(&run_id).ok().flatten().map(|r| r.scope),
            )
        }
    };
    let total = views.len();
    // Page size: the largest prefix whose text rows fit the summary
    // budget (at least one view). Agents read the text page, which
    // folds same-cause groups into one row (ADR-036), so a folded
    // group costs nothing; sizing by the JSON view (five test labels
    // each) left text pages a few hundred bytes long. The JSON page
    // keeps the 64 KiB cap.
    let text_budget = budget.saturating_sub(256).max(1024);
    let mut page_size = 0usize;
    let (mut text_used, mut json_used) = (0usize, 0usize);
    let mut rows: std::collections::HashSet<String> = std::collections::HashSet::new();
    for view in &views {
        let (key, row) = super::render::failures_text_row(view);
        let text = if rows.contains(&key) { 0 } else { row };
        let json = serde_json::to_vec(view).map_or(0, |b| b.len());
        if page_size > 0 && (text_used + text > text_budget || json_used + json > 60 * 1024) {
            break;
        }
        rows.insert(key);
        text_used += text;
        json_used += json;
        page_size += 1;
    }
    if page_size == 0 {
        page_size = 1;
    }
    // Rows fold only within a page, and later pages fold less than the
    // first, so shrink the size until every page fits the text budget.
    let fits = |size: usize| {
        views.chunks(size).all(|chunk| {
            let mut keys = std::collections::HashSet::new();
            let used: usize = chunk
                .iter()
                .map(|v| {
                    let (key, row) = super::render::failures_text_row(v);
                    if keys.insert(key) { row } else { 0 }
                })
                .sum();
            chunk.len() == 1 || used <= text_budget
        })
    };
    while page_size > 1 && !fits(page_size) {
        page_size -= 1;
    }
    let start = page.saturating_sub(1).saturating_mul(page_size);
    let page_views: Vec<serde_json::Value> = if start >= total {
        Vec::new()
    } else {
        views[start..(start + page_size).min(total)].to_vec()
    };
    let shown = page_views.len();
    let mut result = ReadResult::new(serde_json::json!({
        "groups_total": total,
        "groups_shown": shown,
        "page": page,
        "page_size": page_size,
        "groups": page_views,
        "truncated": {"groups": total.saturating_sub(shown), "tests": 0},
    }));
    result.run_id = Some(reference_id.clone());
    result.phase = phase;
    result.status = status;
    result.scope = run_scope;
    if let Some(first) = result.data["groups"].as_array().and_then(|a| a.first())
        && let Some(reference) = first["ref"].as_str()
    {
        result.next = vec![serde_json::json!({
            "command": "detail",
            "args": {"ref": reference},
        })];
    }
    Ok(result)
}

/// `detail <group_ref> [--offset N] [--limit N]` (default limit 50,
/// page capped at 64 KiB).
pub fn detail(
    root: &Path,
    state_dir: Option<PathBuf>,
    group_ref: &str,
    offset: usize,
    limit: usize,
    cfg: &Config,
    secrets: &[String],
) -> Result<ReadResult, ServiceError> {
    if limit == 0 {
        return Err(ServiceError::usage(
            "usage",
            "limit must be at least 1",
            "pass --limit 1..=200",
        ));
    }
    let limit = limit.min(200);
    let (dir, store) = require_store(root, state_dir)?;
    let (run_id, fp_strict) = store.resolve_group_ref(group_ref)?;
    // The reader may not share the producing run's environment.
    let secrets = &secrets_for_run(&dir, &run_id, secrets);
    let cfg_owned = with_patterns(cfg, patterns_for_run(&dir, &run_id, cfg));
    let cfg = &cfg_owned;
    let meta = store.meta(&run_id)?.ok_or_else(|| {
        ServiceError::coded(
            "internal",
            6,
            format!("meta.json missing for run {run_id}"),
            "fasttest doctor --json reports store health",
        )
    })?;
    let group = meta
        .groups
        .iter()
        .find(|g| g.group.fp_strict.as_str() == fp_strict)
        .ok_or_else(|| {
            ServiceError::usage(
                "group_not_found",
                format!("group not found: {group_ref}"),
                "fasttest failures last --json lists group refs",
            )
        })?;
    let mut occurrences: Vec<&fasttest_store::MetaOccurrence> = meta
        .occurrences
        .iter()
        .filter(|o| o.fp_strict == fp_strict)
        .collect();
    occurrences.sort_by_key(|o| o.seq);
    let total = occurrences.len();
    let start = offset.min(total);
    let mut slice: Vec<serde_json::Value> = occurrences[start..]
        .iter()
        .take(limit)
        .map(|occ| occurrence_view(occ, cfg, secrets))
        .collect();
    // Page cap 64 KiB: shrink from the tail until the page fits.
    while slice.len() > 1 && page_len(&slice) > 64 * 1024 {
        slice.pop();
    }
    let returned = slice.len();
    let next_offset = if start + returned < total {
        Some(start + returned)
    } else {
        None
    };
    let siblings: Vec<String> = meta
        .groups
        .iter()
        .filter(|g| {
            g.group.fp_strict.as_str() != fp_strict && g.group.cluster == group.group.cluster
        })
        .map(|g| format_group_ref(&run_id, g.group.fp_strict.as_str()))
        .collect();
    let metas = load_metas(&dir);
    let mut seen: Vec<&RunMeta> = metas
        .iter()
        .filter(|m| {
            m.groups
                .iter()
                .any(|g| g.group.fp_stable == group.group.fp_stable)
        })
        .collect();
    seen.sort_by_key(|m| m.started_at);
    let history = serde_json::json!({
        "first_seen_run": seen.first().map(|m| m.run_id.as_str()),
        "last_seen_run": seen.last().map(|m| m.run_id.as_str()),
        "seen_runs": seen.len(),
        "aggregated": store.has_folded_results().unwrap_or(false),
    });
    // Regression annotation for this group's tests (ADR-011).
    let mut is_regression = false;
    {
        let mut seen_tests: Vec<String> = Vec::new();
        for occ in &occurrences {
            if let Some(t) = &occ.test {
                let label = test_label(t);
                if seen_tests.contains(&label) {
                    continue;
                }
                seen_tests.push(label);
                if super::history::is_regression_test(&store, root, &run_id, t).unwrap_or(false) {
                    is_regression = true;
                    break;
                }
            }
        }
    }
    let (phase, status) = meta_phase_status(&meta);
    // Same `new` derivation as the run summary and `failures`
    // (VAL-DISTILL-006): detail used to omit the flag entirely, so a
    // reader could not tell a first-seen failure from a recurring one.
    // It keys on `fp_stable` like every other surface — `fp_strict`
    // carries the line/params and would read a repeat as new.
    let fp_stable = group.group.fp_stable.as_str();
    let is_new = super::history::is_new_group(&store, &run_id, fp_stable)
        .unwrap_or_else(|_| !seen_before(&metas, &meta, fp_stable));
    let mut result = ReadResult::new(serde_json::json!({
        "ref": format_group_ref(&run_id, &fp_strict),
        "run_id": run_id.as_str(),
        "offset": start,
        "limit": limit,
        "total": total,
        "next_offset": next_offset,
        "occurrences": slice,
        "new": is_new,
        "cluster_id": fasttest_core::cluster_id(&group.group.cluster),
        "cluster_siblings": siblings,
        "regression": is_regression,
        "history": history,
        "message": redact_text(
            truncate_bytes(&group.group.representative.message, 4096),
            cfg,
            secrets
        ),
        "snippet": snippet_value(&meta, group, cfg, secrets),
        "fingerprint_inputs": redact_value(&group.fp_inputs, cfg, secrets),
    }));
    result.run_id = Some(run_id);
    result.phase = phase;
    result.status = status;
    result.scope = Some(meta.scope.clone());
    Ok(result)
}

fn page_len(slice: &[serde_json::Value]) -> usize {
    slice
        .iter()
        .map(|v| serde_json::to_vec(v).map_or(0, |b| b.len()))
        .sum()
}

fn occurrence_view(
    occ: &fasttest_store::MetaOccurrence,
    cfg: &Config,
    secrets: &[String],
) -> serde_json::Value {
    let (test, params) = match &occ.test {
        Some(t) => (
            Some(redact_text(&test_label(t), cfg, secrets)),
            Some(redact_text(&t.params, cfg, secrets)),
        ),
        None => (None, None),
    };
    serde_json::json!({
        "test": test,
        "params": params,
        "raw_span": occ.raw_span.as_ref().map(|s| serde_json::json!({
            "stream": value(&s.stream),
            "start": s.start,
            "end": s.end,
        })),
        "frames": occ.frames.iter().map(|f| serde_json::json!({
            "file": redact_text(&f.file, cfg, secrets),
            "line": f.line,
            "col": f.col,
            "func": f.func.as_ref().map(|x| redact_text(x, cfg, secrets)),
            "origin": value(&f.origin),
        })).collect::<Vec<_>>(),
    })
}

/// Minimal base64 encoder (raw payloads in JSON mode).
fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            u32::from(chunk[0]),
            u32::from(*chunk.get(1).unwrap_or(&0)),
            u32::from(*chunk.get(2).unwrap_or(&0)),
        ];
        let n = (b[0] << 16) | (b[1] << 8) | b[2];
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// `raw <run> --stream stdout|stderr [--offset N] [--len N] [--unredacted]`.
#[allow(clippy::too_many_arguments)]
pub fn raw(
    root: &Path,
    state_dir: Option<PathBuf>,
    reference: &str,
    stream: &str,
    offset: usize,
    len: Option<usize>,
    unredacted: bool,
    cfg: &Config,
    secrets: &[String],
) -> Result<ReadResult, ServiceError> {
    let requested = len.unwrap_or(65536);
    if requested > 65536 {
        return Err(ServiceError::usage(
            "usage",
            format!("len {requested} exceeds the 65536 byte cap"),
            "page through the stream with --offset/--len",
        ));
    }
    if stream != "stdout" && stream != "stderr" {
        return Err(ServiceError::usage(
            "usage",
            format!("unknown stream {stream:?}"),
            "--stream stdout|stderr",
        ));
    }
    let (_dir, store, run_id) = resolve_run(root, state_dir, reference)?;
    let row = store.run_row(&run_id)?.ok_or_else(|| {
        ServiceError::usage(
            "run_not_found",
            format!("run not found: {reference}"),
            "fasttest status --json lists verified runs; `last` selects the most recent run",
        )
    })?;
    // Raw streams stay verbatim on disk (VAL-EXEC-009); redaction of
    // the returned window needs the producing run's secrets and
    // patterns too.
    let secrets = &secrets_for_run(store.dir(), &run_id, secrets);
    let cfg_owned = with_patterns(cfg, patterns_for_run(store.dir(), &run_id, cfg));
    let cfg = &cfg_owned;
    if row.raw_pruned {
        return Err(ServiceError::coded(
            "raw_pruned",
            3,
            format!("raw output for run {run_id} was pruned by retention"),
            "rerun to recapture raw output",
        ));
    }
    let path = store.dir().join("runs").join(run_id.as_str()).join(stream);
    let all = std::fs::read(&path).map_err(|e| {
        ServiceError::coded("io", 3, format!("reading {}: {e}", path.display()), "")
    })?;
    let total = all.len();
    let bytes = if unredacted {
        let end = offset.saturating_add(requested).min(total);
        if offset >= total {
            Vec::new()
        } else {
            all[offset..end].to_vec()
        }
    } else {
        fasttest_core::redact_range(&all, offset, requested, secrets, &patterns(cfg))
    };
    let returned = bytes.len();
    let mut result = ReadResult::new(serde_json::json!({
        "stream": stream,
        "offset": offset,
        "len": returned,
        "total_bytes": total,
        "truncated": offset.saturating_add(returned) < total,
        "unredacted": unredacted,
        "content": String::from_utf8_lossy(&bytes).into_owned(),
        "content_base64": base64_encode(&bytes),
    }));
    result.scope = Some(row.scope.clone());
    if let Ok(Some(meta)) = store.meta(&run_id) {
        let (phase, status) = meta_phase_status(&meta);
        result.phase = phase;
        result.status = status;
    }
    result.run_id = Some(run_id);
    result.payload_bytes = Some(bytes);
    Ok(result)
}

/// `status [--runner/--suite]`: exit 0 iff a verified run exists at
/// the current tree hash for the scope (P1 tree hash; P3 refines).
/// Unscoped status in a repo with configured `[suites]` requires
/// every configured suite verified at the current tree (matched by
/// the suite run's `scope_key` `suite:<name>`); deriving the
/// required set from past frameworks instead would go green after
/// a single suite verifies when several suites share a framework,
/// or when a configured suite has simply never run (VAL-CLI-007
/// false green, scrutiny round 1).
pub fn status(
    root: &Path,
    state_dir: Option<PathBuf>,
    runner: Option<&str>,
    suite: Option<&str>,
    cfg: &Config,
) -> Result<ReadResult, ServiceError> {
    let dir = resolve_dir(root, state_dir)?;
    let canonical = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let current = tree_hash_of(&canonical);
    let metas = load_metas(&dir);
    let matches = |meta: &RunMeta| -> bool {
        if let Some(want) = runner {
            let name = serde_json::to_string(&meta.framework).unwrap_or_default();
            if name.trim_matches('"') != want {
                return false;
            }
        }
        if let Some(want) = suite
            && meta.scope_key != format!("suite:{want}")
        {
            return false;
        }
        true
    };
    let verified_here = |meta: &RunMeta| -> bool {
        matches!(meta.status, MetaStatus::Done { verified: true, .. })
            && meta.tree_hash.is_some()
            && meta.tree_hash == current
    };
    let mut frameworks: Vec<String> = Vec::new();
    for meta in &metas {
        if matches!(meta.status, MetaStatus::Done { .. }) {
            let name = serde_json::to_string(&meta.framework).unwrap_or_default();
            let name = name.trim_matches('"').to_owned();
            if !frameworks.contains(&name) {
                frameworks.push(name);
            }
        }
    }
    // Latest verified-at-current-tree run for one configured suite,
    // matched by the scope key suite runs store (`suite:<name>`).
    let suite_run = |name: &str| -> Option<&RunMeta> {
        let key = format!("suite:{name}");
        metas
            .iter()
            .filter(|m| verified_here(m) && m.scope_key == key)
            .max_by_key(|m| m.started_at)
    };
    let scoped = runner.is_some() || suite.is_some();
    let (verified, verified_run) = if scoped {
        let found = metas
            .iter()
            .filter(|m| matches(m) && verified_here(m))
            .max_by_key(|m| m.started_at);
        (found.is_some(), found.map(|m| m.run_id.clone()))
    } else if !cfg.suites.is_empty() {
        // Required scopes come from the configured suites, never
        // from distinct past frameworks: a suite that never ran is
        // still required, and several suites may share a framework.
        let ok = cfg.suites.keys().all(|name| suite_run(name).is_some());
        (ok, None)
    } else if frameworks.is_empty() {
        (false, None)
    } else {
        let ok = frameworks.iter().all(|fw| {
            metas.iter().any(|m| {
                verified_here(m)
                    && serde_json::to_string(&m.framework)
                        .unwrap_or_default()
                        .trim_matches('"')
                        == fw
            })
        });
        (ok, None)
    };
    let per_framework: Vec<serde_json::Value> = frameworks
        .iter()
        .map(|fw| {
            let run = metas
                .iter()
                .filter(|m| {
                    verified_here(m)
                        && serde_json::to_string(&m.framework)
                            .unwrap_or_default()
                            .trim_matches('"')
                            == fw.as_str()
                })
                .max_by_key(|m| m.started_at);
            serde_json::json!({
                "framework": fw,
                "verified": run.is_some(),
                "run_id": run.map(|m| m.run_id.as_str()),
            })
        })
        .collect();
    let mut data = serde_json::json!({
        "tree_hash": current,
        "verified": verified,
        "frameworks": per_framework,
    });
    if !cfg.suites.is_empty() {
        let per_suite: Vec<serde_json::Value> = cfg
            .suites
            .keys()
            .map(|name| {
                let run = suite_run(name);
                serde_json::json!({
                    "suite": name,
                    "verified": run.is_some(),
                    "run_id": run.map(|m| m.run_id.as_str()),
                })
            })
            .collect();
        data["suites"] = serde_json::Value::Array(per_suite);
    }
    let mut result = ReadResult::new(data);
    result.run_id = verified_run;
    result.exit_code = if verified { 0 } else { 7 };
    let mut status_obj = serde_json::json!({
        "phase": "done",
        "scope": {"kind": "full"},
        "verified": verified,
        "exit_code": result.exit_code,
    });
    if verified {
        status_obj["verdict"] = serde_json::json!("passed");
    }
    result.status_value = Some(status_obj);
    Ok(result)
}

/// `history [--test <id>|--group <fp>] [--limit N]`: store-backed
/// (ADR-011). Responses carry `history_depth` (done runs in the
/// store) and `aggregated` (results folded into `test_stats`).
/// All strings are redacted (T3) before they reach the envelope;
/// MCP `test_history` renders the identical bytes.
pub fn history(
    root: &Path,
    state_dir: Option<PathBuf>,
    test: Option<&str>,
    group: Option<&str>,
    limit: usize,
    cfg: &Config,
    secrets: &[String],
) -> Result<ReadResult, ServiceError> {
    let limit = limit.clamp(1, 200);
    let dir = resolve_dir(root, state_dir)?;
    let Some(store) = open_reader_if_db(&dir)? else {
        return Ok(ReadResult::new(serde_json::json!({
            "entries": [],
            "aggregated": false,
            "history_depth": 0,
        })));
    };
    let aggregated = store.has_folded_results().unwrap_or(false);
    let history_depth = store.history_depth().unwrap_or(0);
    // Aggregated surfaces span many runs: redact anything any of
    // them recorded, not just this session's environment (T3).
    let secrets = &secrets_for_dir(&dir, secrets);
    let cfg_owned = with_patterns(cfg, patterns_for_dir(&dir, cfg));
    let cfg = &cfg_owned;
    let mut entries: Vec<serde_json::Value> = Vec::new();
    if let Some(want) = test {
        // Match against redacted labels, as before; merge the
        // matched tests' histories newest-first.
        let mut matched: Vec<(i64, String)> = Vec::new();
        for (tid, test_id) in store.all_tests()? {
            let label = redact_text(&test_label(&test_id), cfg, secrets);
            if label == want || label.contains(want) {
                matched.push((tid, label));
            }
        }
        let mut rows: Vec<(i64, String, RunId, serde_json::Value)> = Vec::new();
        for (tid, label) in &matched {
            for e in store.test_history(*tid, limit)? {
                rows.push((
                    e.started_at,
                    label.clone(),
                    e.run_id.clone(),
                    serde_json::json!({
                        "run_id": e.run_id.as_str(),
                        "started_at": e.started_at,
                        "test": label,
                        "outcome": value(&e.outcome),
                        "tree_hash": e.tree_hash,
                        "env_fp": e.env_fp,
                        "git_head": e.git_head,
                        "verified": e.verified,
                        "kind": e.kind,
                    }),
                ));
            }
        }
        rows.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.2.as_str().cmp(a.2.as_str()))
                .then_with(|| a.1.cmp(&b.1))
        });
        entries = rows.into_iter().take(limit).map(|(_, _, _, v)| v).collect();
    } else if let Some(want) = group {
        for e in store.group_history(want, limit)? {
            entries.push(serde_json::json!({
                "run_id": e.run_id.as_str(),
                "started_at": e.started_at,
                "ref": format_group_ref(&e.run_id, &e.fp_strict),
                "fp_stable": e.fp_stable.chars().take(12).collect::<String>(),
                "count": e.count,
                "origin": e.origin,
                "kind": e.kind,
            }));
        }
    } else {
        for row in store.recent_runs(limit)? {
            entries.push(serde_json::json!({
                "run_id": row.id.as_str(),
                "started_at": row.started_at,
                "kind": row.kind,
                "framework": value(&row.framework),
                "scope_key": row.scope_key,
                "verdict": row.verdict.map(|v| value(&v)),
                "verified": row.verdict.is_some().then_some(row.verified),
                "exit_code": row.exit_code,
                "tree_hash": row.tree_hash,
                "env_fp": row.env_fp,
                "git_head": row.git_head,
            }));
        }
    }
    Ok(ReadResult::new(serde_json::json!({
        "entries": entries,
        "aggregated": aggregated,
        "history_depth": history_depth,
    })))
}

/// `flaky`: tests passing the ADR-011 flaky detection rule,
/// scored with the store EWMA over the last 50 eligible runs.
/// Each entry carries `flaky:{flips, window}` plus the flat
/// counters; responses carry `history_depth` and `aggregated`.
pub fn flaky(
    root: &Path,
    state_dir: Option<PathBuf>,
    cfg: &Config,
    secrets: &[String],
) -> Result<ReadResult, ServiceError> {
    let dir = resolve_dir(root, state_dir)?;
    let Some(store) = open_reader_if_db(&dir)? else {
        return Ok(ReadResult::new(serde_json::json!({
            "flaky": [],
            "aggregated": false,
            "history_depth": 0,
        })));
    };
    let mut entries: Vec<serde_json::Value> = Vec::new();
    // Flaky spans many runs: use every recorded secret (T3).
    let secrets = &secrets_for_dir(&dir, secrets);
    let cfg_owned = with_patterns(cfg, patterns_for_dir(&dir, cfg));
    let cfg = &cfg_owned;
    for entry in store.flaky_tests()? {
        let label = redact_text(&test_label(&entry.test), cfg, secrets);
        let stats = &entry.stats;
        let score = (stats.flaky_score * 10000.0).round() / 10000.0;
        entries.push(serde_json::json!({
            "test": label,
            "observations": stats.eligible,
            "passed": stats.passed,
            "failed": stats.failed,
            "flips": stats.flips_window,
            "window": stats.window,
            "flaky_score": score,
            "flaky": {
                "flips": stats.flips_window,
                "window": stats.window,
            },
            "first_seen_run": entry.first_seen_run.as_ref().map(|r| r.as_str()),
            "last_seen_run": entry.last_seen_run.as_ref().map(|r| r.as_str()),
        }));
    }
    entries.sort_by(|a, b| {
        let fa = a["flips"].as_u64().unwrap_or(0);
        let fb = b["flips"].as_u64().unwrap_or(0);
        fb.cmp(&fa).then_with(|| {
            a["test"]
                .as_str()
                .unwrap_or_default()
                .cmp(b["test"].as_str().unwrap_or_default())
        })
    });
    Ok(ReadResult::new(serde_json::json!({
        "flaky": entries,
        "aggregated": store.has_folded_results().unwrap_or(false),
        "history_depth": store.history_depth().unwrap_or(0),
    })))
}

/// `plan [--runner <fw>] [--base <run>] [--select=coverage]`:
/// spawns nothing, creates no run. Returns the identical ADR-009
/// selection a `run --affected` would use on this tree (S2),
/// including selector argv and machine-readable Full reasons
/// (S3). `select_coverage` is the P7 deferred opt-in (ADR-024):
/// the plan is always Full with `coverage_tier_deferred`.
pub fn plan(
    root: &Path,
    state_dir: Option<PathBuf>,
    runner: Option<&str>,
    base: Option<&str>,
    select_coverage: bool,
    cfg: &Config,
) -> Result<ReadResult, ServiceError> {
    let canonical = std::fs::canonicalize(root).map_err(|e| {
        ServiceError::usage(
            "root_not_found",
            format!("root {}: {e}", root.display()),
            "run from inside the repository or pass --root <dir>",
        )
    })?;
    if let Some(reference) = base {
        let (_dir, store, _run_id) = resolve_run(root, state_dir.clone(), reference)?;
        let _ = store;
    }
    let framework = match runner {
        Some(name) => super::framework_of_runner(name).ok_or_else(|| {
            ServiceError::usage(
                "runner_not_detected",
                format!("runner {name:?} is not a known runner"),
                "pass --runner cargo|nextest|igl|pytest|vitest|jest|go|tsc",
            )
        })?,
        None => super::detect_framework_from_root(&canonical, cfg)?,
    };
    let dir = resolve_dir(root, state_dir).unwrap_or_else(|_| canonical.join(".fasttest"));
    let metas = load_metas(&dir);
    let input = crate::select::SelectionInput {
        root: canonical.clone(),
        framework,
        user_args: Vec::new(),
        base_ref: base.map(ToOwned::to_owned),
        coverage_opt_in: select_coverage,
        cfg: crate::select::SelectCfg {
            always_full_globs: cfg.always_full_globs.clone(),
            max_changed_ratio: cfg.max_changed_ratio,
        },
        extra_env: cfg.redact_env_allowlist.clone(),
        tool: crate::select::tool_identity(&canonical, framework),
    };
    let outcome = crate::select::compute_selection(&input, &metas);
    let scope = outcome.selection.scope_json();
    let selector = match &outcome.selection {
        crate::select::Selection::Full { .. } => "full",
        crate::select::Selection::Subset {
            tier: crate::select::Tier::Graph,
            ..
        } => "graph",
        crate::select::Selection::Subset {
            tier: crate::select::Tier::Native,
            ..
        } => "native",
    };
    let mut result = ReadResult::new(serde_json::json!({
        "runner": runner,
        "framework": serde_json::to_value(framework).unwrap_or(serde_json::Value::Null),
        "base": base,
        "baseline_run": outcome.baseline_run,
        "spawns": false,
        "selector": selector,
        "tier": outcome.selection.tier().map(|t| t.as_str()),
        "reasons": outcome.selection.reasons(),
        "selected": outcome.selection.selected(),
        "selector_args": outcome.selection.selector_args(),
        "scope_key": outcome.scope_key,
        "tree_hash": if outcome.snapshot.timed_out {
            serde_json::Value::Null
        } else {
            serde_json::Value::String(outcome.snapshot.tree_hash.clone())
        },
        "changed_files": outcome.changed.len(),
        "changed": outcome.changed.iter().map(|c| {
            serde_json::json!({
                "path": c.path,
                "kind": match c.kind {
                    crate::select::ChangeKind::Added => "added",
                    crate::select::ChangeKind::Modified => "modified",
                    crate::select::ChangeKind::Deleted => "deleted",
                },
            })
        }).collect::<Vec<_>>(),
        "scope": scope,
    }));
    result.warnings = outcome.warnings;
    Ok(result)
}

/// `trust [--revoke]`: record/revoke sha256 trust of the repo
/// `fasttest.toml` in the state dir (ADR-012).
pub fn trust(
    root: &Path,
    state_dir: Option<PathBuf>,
    revoke: bool,
) -> Result<ReadResult, ServiceError> {
    let (canonical, store, prepared) = open_writer_store(root, state_dir)?;
    let cfg_path = canonical.join("fasttest.toml");
    if revoke {
        config::revoke_trust(&prepared.dir);
        let mut result = ReadResult::new(serde_json::json!({
            "trusted": false,
            "revoked": true,
            "config": cfg_path.to_string_lossy(),
        }));
        attach_recovery(&mut result, &store);
        return Ok(result);
    }
    if !cfg_path.is_file() {
        return Err(ServiceError::usage(
            "config_invalid",
            format!("no fasttest.toml at {}", canonical.display()),
            "create fasttest.toml in the repository root first",
        ));
    }
    let digest = config::record_trust(&prepared.dir, &cfg_path)
        .map_err(|e| ServiceError::usage("config_invalid", e.message.clone(), ""))?;
    let mut result = ReadResult::new(serde_json::json!({
        "trusted": true,
        "revoked": false,
        "config": cfg_path.to_string_lossy(),
        "sha256": digest,
    }));
    attach_recovery(&mut result, &store);
    Ok(result)
}

/// Trust state for MCP gating (P2): `true` iff the recorded digest
/// matches the current file.
#[allow(dead_code)]
pub fn is_trusted(root: &Path, state_dir: Option<PathBuf>) -> bool {
    let Ok(dir) = resolve_dir(root, state_dir) else {
        return false;
    };
    let Ok(canonical) = std::fs::canonicalize(root) else {
        return false;
    };
    config::trust_status(&dir, &canonical.join("fasttest.toml")) == TrustStatus::Trusted
}

/// `cancel <run>`: signal a still-running run's supervisor;
/// finished runs report their phase (idempotent).
pub fn cancel(
    root: &Path,
    state_dir: Option<PathBuf>,
    reference: &str,
) -> Result<ReadResult, ServiceError> {
    let (_dir, store, run_id) = resolve_run(root, state_dir, reference)?;
    let row = store.run_row(&run_id)?.ok_or_else(|| {
        ServiceError::usage(
            "run_not_found",
            format!("run not found: {reference}"),
            "fasttest status --json lists verified runs; `last` selects the most recent run",
        )
    })?;
    let mut result = ReadResult::new(serde_json::json!({
        "run_id": run_id.as_str(),
        "phase": row.status,
        "cancelled": false,
    }));
    result.run_id = Some(run_id.clone());
    if row.status == "running"
        && let Some(pid) = row.supervisor_pid
        && pid > 0
    {
        let sent = u32::try_from(pid).is_ok_and(super::detached::signal_supervisor);
        if sent {
            result.data["cancelled"] = serde_json::Value::Bool(true);
            result.warnings.push("orphans_killed".to_owned());
        } else {
            result.data["reason"] = serde_json::json!("supervisor_not_signalled");
        }
    }
    Ok(result)
}

/// `gc`: retention pruning (ADR-011) — expired leases, then the
/// 100-run / 1 GiB first-hit caps over unpinned runs (pinned =
/// active leases, baselines, latest failing per scope_key,
/// running runs), `.trash` resume, and results folding into
/// `test_stats`. Warns `retention_pinned_exceeds_budget` when
/// pinned runs alone exceed a cap.
pub fn gc(
    root: &Path,
    state_dir: Option<PathBuf>,
    cfg: &Config,
) -> Result<ReadResult, ServiceError> {
    let (_canonical, store, prepared) = open_writer_store(root, state_dir)?;
    let report = store.run_gc(
        &fasttest_store::RetentionConfig {
            max_runs: cfg.retention_max_runs,
            max_raw_bytes: cfg.retention_max_raw,
            results_runs: cfg.retention_results_runs,
        },
        now_ms(),
    )?;
    let metas = load_metas(&prepared.dir);
    let mut result = ReadResult::new(serde_json::json!({
        "runs": metas.len(),
        "raw_bytes": report.raw_bytes_retained,
        "leases_pruned": report.leases_pruned,
        "pruned_runs": report.pruned_runs.len(),
        "pruned_run_ids": report.pruned_runs.iter().map(|r| r.as_str()).collect::<Vec<_>>(),
        "pruned_bytes": report.pruned_bytes,
        "pinned_runs": report.pinned_runs,
        "pinned_exceeds_budget": report.pinned_exceeds_budget,
        "folded_results": report.folded_results,
        "trash_resumed": report.trash_resumed,
        "retained_runs": report.runs_retained,
        "retained_raw_bytes": report.raw_bytes_retained,
    }));
    if report.pinned_exceeds_budget {
        result
            .warnings
            .push("retention_pinned_exceeds_budget".to_owned());
    }
    attach_recovery(&mut result, &store);
    Ok(result)
}

/// `reindex`: rebuild the DB from `runs/*/meta.json`.
pub fn reindex(root: &Path, state_dir: Option<PathBuf>) -> Result<ReadResult, ServiceError> {
    let canonical = std::fs::canonicalize(root).map_err(|e| {
        ServiceError::usage(
            "root_not_found",
            format!("root {}: {e}", root.display()),
            "run from inside the repository or pass --root <dir>",
        )
    })?;
    let request = StateDirRequest {
        explicit: explicit_state_dir(state_dir),
        xdg_state_home: std::env::var_os("XDG_STATE_HOME").map(PathBuf::from),
        home: std::env::var_os("HOME").map(PathBuf::from),
    };
    let prepared = prepare_state_dir(&canonical, &request, None)?;
    let report = Store::reindex(&prepared.dir)?;
    Ok(ReadResult::new(serde_json::json!({
        "runs_indexed": report.runs_indexed,
        "groups_indexed": report.groups_indexed,
        "occurrences_indexed": report.occurrences_indexed,
        "results_indexed": report.results_indexed,
        "manifests_indexed": report.manifests_indexed,
        "skipped_metas": report.skipped_metas.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
        "corrupt_backup": report.corrupt_backup.map(|p| p.display().to_string()),
    })))
}

/// One self-contained JSONL record for a run (VAL-ECO-001):
/// meta.json/CONTRACTS §2 shapes, `schema_version`-stamped.
/// The whole record is redacted+sanitized afterwards (T3), so
/// argv/cwd/messages/snippet-ish fields never leak raw secrets.
fn export_record(meta: &RunMeta, cfg: &Config, secrets: &[String]) -> serde_json::Value {
    let (phase, status) = meta_phase_status(meta);
    let status_value = match &status {
        Some(s) => serde_json::json!({
            "phase": phase,
            "verdict": s.verdict(),
            "scope": value(&meta.scope),
            "verified": s.verified(),
            "exit_code": s.exit_code(),
        }),
        None => serde_json::json!({
            "phase": phase,
            "verdict": null,
            "scope": value(&meta.scope),
            "verified": false,
            "exit_code": null,
        }),
    };
    let mut sorted_groups: Vec<&fasttest_store::MetaGroup> = meta.groups.iter().collect();
    sorted_groups.sort_by_key(|g| g.rank);
    let groups: Vec<serde_json::Value> = sorted_groups
        .iter()
        .map(|group| {
            let rep = &group.group.representative;
            let tests: Vec<String> = meta
                .occurrences
                .iter()
                .filter(|o| o.fp_strict == group.group.fp_strict.as_str())
                .filter_map(|o| o.test.as_ref().map(test_label))
                .collect();
            serde_json::json!({
                "ref": format_group_ref(&meta.run_id, group.group.fp_strict.as_str()),
                "fp_strict": group.group.fp_strict.as_str(),
                "fp_stable": group.group.fp_stable.as_str(),
                "rank": group.rank,
                "origin": value(&rep.origin),
                "kind": value(&rep.kind),
                "count": group.group.count,
                "error_type": rep.error_type,
                "message": truncate_bytes(&rep.message, 1024),
                "site": rep.site.as_ref().map(|s| serde_json::json!({
                    "file": s.file, "line": s.line, "col": s.col, "symbol": s.symbol,
                })),
                "tests": tests,
                "cluster_size": group.group.cluster_size,
            })
        })
        .collect();
    let tests: Vec<serde_json::Value> = meta
        .tests
        .iter()
        .map(|t| {
            serde_json::json!({
                "test": value(&t.test),
                "attempt": t.attempt,
                "outcome": value(&t.outcome),
                "duration_ms": t.duration_ms,
            })
        })
        .collect();
    let record = serde_json::json!({
        "schema_version": fasttest_core::SCHEMA_VERSION,
        "type": "run",
        "run_id": meta.run_id.as_str(),
        "kind": meta.kind,
        "framework": value(&meta.framework),
        "invocation": value(&meta.invocation),
        "scope": value(&meta.scope),
        "status": status_value,
        "totals": meta.totals.map(|t| value(&t)),
        "tree_hash": meta.tree_hash,
        "git_head": meta.git_head,
        "started_at": meta.started_at,
        "ended_at": meta.ended_at,
        "raw_bytes": meta.raw_bytes,
        "argv": meta.argv,
        "cwd": meta.cwd,
        "parent_run_id": meta.parent_run_id.as_ref().map(|p| p.as_str()),
        "tests": tests,
        "groups": groups,
    });
    let mut record = record;
    if let Some(limit) = &meta.raw_limit {
        // VAL-EXEC-008 / VAL-ECO-001: the sink is a lossless
        // projection of `meta.json`, so a capped run's cap detail
        // (`raw_limit`) travels with it as `raw.limit`, the same
        // object the run envelope shows as `data.raw.limit`.
        // Additive and optional: `schema_version` stays 1 and an
        // uncapped run omits the key entirely, exactly like
        // `meta.json` omits `raw_limit`.
        record["raw"] = serde_json::json!({
            "limit": {
                "reason": limit.reason,
                "cap_bytes": limit.cap_bytes,
                "overshoot_bytes": limit.overshoot_bytes,
                "truncated": limit.truncated,
                "after_exit": limit.after_exit,
            },
        });
    }
    redact_value(&record, cfg, secrets)
}

/// `export [<run>|last]`: JSONL sink (P9, VAL-ECO-001). One
/// self-contained JSON object per run, oldest first; an explicit
/// reference exports just that run. Redacted (T3). The payload
/// bytes are the sink output (stdout or `--out` file).
pub fn export_jsonl(
    root: &Path,
    state_dir: Option<PathBuf>,
    reference: Option<&str>,
    cfg: &Config,
    secrets: &[String],
) -> Result<ReadResult, ServiceError> {
    let dir = resolve_dir(root, state_dir)?;
    let metas = load_metas(&dir);
    let selected: Vec<&RunMeta> = match reference {
        None => metas.iter().collect(),
        Some("last") => match metas.last() {
            Some(m) => vec![m],
            None => Vec::new(),
        },
        Some(reference) => {
            if reference.len() < 6 {
                return Err(ServiceError::usage(
                    "run_not_found",
                    format!("run reference {reference:?} is shorter than 6 chars"),
                    "pass a run prefix (>= 6 chars) or `last`",
                ));
            }
            let hits: Vec<&RunMeta> = metas
                .iter()
                .filter(|m| m.run_id.as_str().starts_with(reference))
                .collect();
            if hits.len() != 1 {
                return Err(ServiceError::usage(
                    "run_not_found",
                    format!("run reference {reference:?} matches {} runs", hits.len()),
                    "pass a unique run prefix (>= 6 chars) or `last`",
                ));
            }
            hits
        }
    };
    let mut payload = String::new();
    // The sink spans many runs: redact every recorded secret (T3)
    // and every recorded pattern (a reader may lack the config).
    let secrets = &secrets_for_dir(&dir, secrets);
    let cfg_owned = with_patterns(cfg, patterns_for_dir(&dir, cfg));
    let cfg = &cfg_owned;
    for meta in &selected {
        let record = export_record(meta, cfg, secrets);
        payload.push_str(&serde_json::to_string(&record).unwrap_or_default());
        payload.push('\n');
    }
    let mut result = ReadResult::new(serde_json::json!({
        "format": "jsonl",
        "runs": selected.len(),
        "records": selected.len(),
        "bytes": payload.len(),
    }));
    if selected.len() == 1 {
        result.run_id = Some(selected[0].run_id.clone());
    }
    result.payload_bytes = Some(payload.into_bytes());
    result.exit_code = 0;
    Ok(result)
}

/// Honest per-platform supervision wording (ADR-019, VAL-ECO-006).
/// Windows is UNSUPPORTED today: Job Objects are a P9-earliest
/// possibility, not shipped — no pidfd/subreaper/cgroup guarantee
/// is claimed there. macOS posture is best-effort (process groups
/// only, orphans unknown). Pure for unit testing on any host.
fn platform_detail(os: &str) -> String {
    match os {
        "linux" => "Linux: pidfd + subreaper orphan sweep available".to_owned(),
        "macos" => "macOS: no subreaper and no cgroup (ADR-019); process-group supervision only, orphans reported as unknown".to_owned(),
        "windows" => "Windows: unsupported (Job Objects not shipped, ADR-019/026); no pidfd, subreaper or cgroup guarantees apply".to_owned(),
        other => format!("{other}: best-effort supervision; Linux guarantees (pidfd, subreaper, cgroup) do not apply"),
    }
}

/// `doctor [--json]`: store health report.
pub fn doctor(root: &Path, state_dir: Option<PathBuf>) -> Result<ReadResult, ServiceError> {
    let dir = resolve_dir(root, state_dir)?;
    let mut checks: Vec<serde_json::Value> = Vec::new();
    let db_path = dir.join("state.db");
    let mut all_ok = true;
    let runs = load_metas(&dir).len();
    if db_path.is_file() {
        match Store::open_reader(&dir) {
            Ok(store) => {
                let integrity = store.check_integrity().unwrap_or(false);
                all_ok &= integrity;
                checks.push(serde_json::json!({
                    "name": "store_integrity", "ok": integrity,
                    "detail": if integrity { "quick_check ok" } else { "quick_check failed" },
                }));
                let newer = store.newer_schema_version();
                let schema_ok = newer.is_none();
                all_ok &= schema_ok;
                checks.push(serde_json::json!({
                    "name": "schema_version", "ok": schema_ok,
                    "detail": match newer {
                        Some(v) => format!("database schema {v} is newer than this binary"),
                        None => "current".to_owned(),
                    },
                }));
                checks.push(serde_json::json!({
                    "name": "schema_version_value", "ok": true,
                    "detail": format!("{}", fasttest_core::SCHEMA_VERSION),
                }));
            }
            Err(e) => {
                all_ok = false;
                checks.push(serde_json::json!({
                    "name": "store_integrity", "ok": false,
                    "detail": e.to_string(),
                }));
            }
        }
    } else {
        all_ok = false;
        checks.push(serde_json::json!({
            "name": "store_integrity", "ok": false,
            "detail": "no state.db yet (no runs recorded)",
        }));
    }
    checks.push(serde_json::json!({
        "name": "runs_indexed", "ok": true,
        "detail": format!("{runs} run metas present"),
    }));
    // Platform supervision guarantees (ADR-019) and opt-in cgroup
    // isolation (ADR-025) are capabilities, not health: they are
    // reported honestly but never flip `healthy` — `--isolate=cgroup`
    // is opt-in, and macOS is supported best-effort. Neither is
    // faked: an unavailable cgroup preflight here is the same one
    // `execute` enforces before spawn.
    let platform_detail = platform_detail(std::env::consts::OS);
    checks.push(serde_json::json!({
        "name": "platform", "ok": true,
        "detail": platform_detail,
    }));
    match fasttest_exec::cgroup_available() {
        Ok(()) => checks.push(serde_json::json!({
            "name": "cgroup_isolation", "ok": true,
            "detail": "systemd-run --user --scope available; --isolate=cgroup kills via cgroup.kill with MemoryMax/CPUQuota limits",
        })),
        Err(reason) => checks.push(serde_json::json!({
            "name": "cgroup_isolation", "ok": false,
            "detail": format!("unavailable: {reason}; --isolate=cgroup fails with spawn_failed (exit 3), never runs unisolated silently"),
        })),
    }
    let mut result = ReadResult::new(serde_json::json!({
        "schema_version": fasttest_core::SCHEMA_VERSION,
        "state_dir": dir.display().to_string(),
        "checks": checks,
        "runs": runs,
        "healthy": all_ok,
    }));
    result.exit_code = if all_ok { 0 } else { 6 };
    Ok(result)
}

/// Arguments for [`rerun`].
#[derive(Clone)]
pub struct RerunRequest {
    pub root: PathBuf,
    pub state_dir: Option<PathBuf>,
    pub reference: String,
    pub timeout: std::time::Duration,
    pub max_raw_bytes: u64,
    pub grace: std::time::Duration,
    pub allow_unverified: bool,
    pub flaky_pass: bool,
    pub idle_timeout: Option<std::time::Duration>,
    pub sweep_orphans: bool,
    /// `[redact] extra_patterns` (`FASTTEST_REDACT_EXTRA_PATTERNS`):
    /// the rerun is a write path, so it must apply the same
    /// write-time redaction as `run` (ADR-027).
    pub redact_patterns: Vec<String>,
    /// `[redact] env_allowlist`: forwarded so the rerun's
    /// `env_fp`/scope key match the run semantics and allowlisted
    /// values are not over-redacted.
    pub extra_env: Vec<String>,
    /// Preallocated run id (MCP detached spawning; see
    /// `detached::spawn_rerun`). `None` allocates inside [`rerun`].
    pub predetermined_run_id: Option<RunId>,
}

/// `rerun [<run>|last]`: rebuild the exact failed ids from the
/// stored run and execute only those (VAL-CLI-006). Scope is
/// `rerun`, so a pass exits 7 (never verified).
pub fn rerun(req: &RerunRequest) -> Result<RunOutcome, ServiceError> {
    let (root, store, prepared) = open_writer_store(&req.root, req.state_dir.clone())?;
    let parent = store.resolve_run_ref(&req.reference)?;
    let meta = store.meta(&parent)?.ok_or_else(|| {
        ServiceError::coded(
            "internal",
            6,
            format!("meta.json missing for run {parent}"),
            "fasttest doctor --json reports store health",
        )
    })?;
    let Some(adapter) = by_framework(meta.framework) else {
        return Err(ServiceError::usage(
            "runner_not_detected",
            format!("no adapter registered for runner {:?}", meta.framework),
            "rerun needs a Tier-1 runner (cargo|nextest|igl|pytest|vitest|tsc)",
        ));
    };
    let mut ids: Vec<TestId> = Vec::new();
    for record in &meta.tests {
        if matches!(
            record.outcome,
            Outcome::Failed | Outcome::Errored | Outcome::Timeout
        ) && !ids.contains(&record.test)
        {
            ids.push(record.test.clone());
        }
    }
    if ids.is_empty() {
        return Err(ServiceError::usage(
            "usage",
            format!("run {parent} has no failed tests to rerun"),
            "fasttest failures last --json shows the last run's failures",
        ));
    }
    let argv_os: Vec<OsString> = meta.argv.iter().map(OsString::from).collect();
    let detection: Detection = adapter
        .detect(&argv_os, &ManifestSnapshot { root: root.clone() })
        .ok_or_else(|| {
            ServiceError::coded(
                "internal",
                6,
                format!("cannot reconstruct the {} invocation from stored argv", {
                    let name = serde_json::to_string(&meta.framework).unwrap_or_default();
                    name.trim_matches('"').to_owned()
                }),
                "run the suite again with fasttest run",
            )
        })?;
    let run_id = req
        .predetermined_run_id
        .clone()
        .unwrap_or_else(fasttest_store::new_run_id);
    let run_dir = prepared.dir.join("runs").join(run_id.as_str());
    std::fs::create_dir_all(run_dir.join("artifacts"))
        .map_err(|e| ServiceError::Io(e.to_string()))?;
    let tail: Vec<OsString> = argv_os
        .iter()
        .skip(detection.args_from.min(argv_os.len()))
        .cloned()
        .collect();
    let plan_req = PlanReq {
        root: root.clone(),
        user_args: tail,
        timeout: req.timeout,
        max_raw_bytes: req.max_raw_bytes,
        selector_args: Vec::new(),
    };
    let base_spec = adapter
        .plan(&detection, &plan_req, &run_dir)
        .map_err(|e| ServiceError::Plan(e.to_string()))?;
    let mut spec = adapter
        .rerun(&base_spec, &ids, &run_dir)
        .map_err(|e| ServiceError::Plan(e.to_string()))?;
    let mut extra_warnings: Vec<String> = Vec::new();
    let argv_bytes: usize = spec.argv.iter().map(|a| a.to_string_lossy().len()).sum();
    if argv_bytes > 128 * 1024 {
        // CONTRACTS: oversized rerun argv falls back to the full
        // suite with a printed reason (warning code).
        spec = base_spec;
        extra_warnings.push("selection_full_fallback".to_owned());
    }
    let mut run_req = RunRequest::new(adapter, detection, root.clone());
    run_req.state_dir = req.state_dir.clone();
    run_req.kind = "rerun".to_owned();
    run_req.scope = Scope::Rerun { of: parent.clone() };
    run_req.parent_run_id = Some(parent.clone());
    run_req.timeout = req.timeout;
    run_req.max_raw_bytes = req.max_raw_bytes;
    run_req.grace = req.grace;
    run_req.allow_unverified = req.allow_unverified;
    run_req.flaky_pass = req.flaky_pass;
    run_req.idle_timeout = req.idle_timeout;
    run_req.sweep_orphans = req.sweep_orphans;
    // A rerun is a write path: without the configured redaction
    // inputs the new run would persist raw pattern/env-secret hits
    // that `run` stores redacted, and the `env_fp` would disagree
    // with the parent (Persistence invariants, ADR-027). The parent's
    // recorded inputs are merged in too, so a rerun from a session
    // that no longer has the producing config still redacts.
    run_req.redact_patterns = req.redact_patterns.clone();
    run_req.extra_env = req.extra_env.clone();
    let parent_recorded = fasttest_store::read_run_secrets(&prepared.dir, &parent);
    if let Some(recorded) = &parent_recorded {
        run_req.inherited_secrets = recorded.secrets.clone();
        for pattern in &recorded.patterns {
            if !run_req.redact_patterns.contains(pattern) {
                run_req.redact_patterns.push(pattern.clone());
            }
        }
    }
    run_req.extra_warnings = extra_warnings;
    apply_spec_overrides(&mut spec, &run_req);
    let mut prof = super::profile::Profiler::from_env();
    execute_core(
        &run_req, &store, &prepared, &root, &run_dir, &run_id, &spec, &mut prof,
    )
}

#[cfg(test)]
mod tests {
    use super::platform_detail;

    #[test]
    fn platform_detail_is_honest_per_os() {
        // VAL-ECO-006: Windows must say unsupported (no Job
        // Objects shipped); macOS must not claim subreaper/cgroup.
        let win = platform_detail("windows");
        assert!(win.contains("unsupported"), "{win}");
        assert!(win.contains("Job Objects not shipped"), "{win}");
        let mac = platform_detail("macos");
        assert!(mac.contains("no subreaper and no cgroup"), "{mac}");
        assert!(mac.contains("unknown"), "{mac}");
        let lin = platform_detail("linux");
        assert!(lin.contains("pidfd"), "{lin}");
    }
}
