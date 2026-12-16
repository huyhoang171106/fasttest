//! The 9 MCP tools (CONTRACTS §3 / ADR-012). Each returns the
//! CLI `--json` envelope as `structuredContent` (byte-identical:
//! the same `service::render` construction the CLI serializes)
//! plus `content[0].text` text rendering. `isError` is true only
//! for exit codes 2/3/6 (ADR-022); test failures are results.

use std::time::{Duration, Instant};

use serde_json::Value;

use super::{Shared, WriterTx};
use crate::config::{CliOverrides, Config};
use crate::service::detached::{self, McpRunParams, RunStatusView};
use crate::service::render::{
    RenderSurface, render_error_envelope, render_read_envelope, render_read_text_for,
    render_run_text_for,
};
use crate::service::{ServiceError, read};

/// Outcome of one `tools/call` dispatch.
pub enum CallOutcome {
    Result(Value),
    RpcError(i64, String),
    /// Cancelled via `notifications/cancelled`: send nothing,
    /// ever, for this request id (ADR-012 cancel race).
    Suppress,
}

fn usage_err(msg: String, hint: &str) -> ServiceError {
    ServiceError::usage("usage", msg, hint)
}

fn load_cfg(shared: &Shared) -> Result<(Config, Vec<String>), ServiceError> {
    let env: Vec<(String, String)> = std::env::vars().collect();
    let cfg = crate::config::load(&shared.root, &CliOverrides::default(), &env)
        .map_err(|e| ServiceError::usage(e.code, e.message.clone(), ""))?;
    let secrets = crate::service::collect_secrets(&cfg);
    Ok((cfg, secrets))
}

fn structured(envelope: &str) -> Value {
    serde_json::from_str(envelope).unwrap_or(Value::Null)
}

fn exit_of(structured_value: &Value) -> u64 {
    structured_value
        .get("status")
        .and_then(|s| s.get("exit_code"))
        .and_then(|e| e.as_u64())
        .unwrap_or(0)
}

/// Successful tool result wrapping an envelope string.
fn ok_result(envelope: &str, text: &str) -> Value {
    let value = structured(envelope);
    let is_error = matches!(exit_of(&value), 2 | 3 | 6);
    serde_json::json!({
        "content": [{"type": "text", "text": text}],
        "structuredContent": value,
        "isError": is_error,
    })
}

/// Tool-level error result: the CLI error envelope, byte-identical.
fn error_result(command: &str, err: &ServiceError) -> Value {
    let envelope = render_error_envelope(command, err);
    let (_code, exit) = err.code_and_exit();
    serde_json::json!({
        "content": [{"type": "text", "text": err.message()}],
        "structuredContent": structured(&envelope),
        "isError": matches!(exit, 2 | 3 | 6),
    })
}

fn read_result(command: &str, result: &read::ReadResult) -> Value {
    let envelope = render_read_envelope(command, result);
    let mut text = render_read_text_for(command, result, RenderSurface::Mcp);
    if command == "raw"
        && let Some(bytes) = &result.payload_bytes
    {
        text = String::from_utf8_lossy(bytes).into_owned();
    }
    ok_result(&envelope, &text)
}

/// Text rendering of a terminal run outcome with the redaction every
/// surface needs: reader-env secrets merged with the producing run's
/// recorded values (T3/VAL-SEC-003).
fn run_text(
    shared: &Shared,
    run_id: &str,
    kind: &str,
    outcome: &crate::service::RunOutcome,
    cfg: &Config,
    secrets: &[String],
    summary_max_bytes: usize,
) -> String {
    let id = fasttest_core::RunId::new(run_id.to_owned());
    let dir = read::resolve_dir(&shared.root, shared.state_dir.clone());
    let merged = dir
        .as_ref()
        .map(|dir| read::secrets_for_run(dir, &id, secrets))
        .unwrap_or_else(|_| secrets.to_vec());
    let patterns_owned = dir
        .as_ref()
        .map(|dir| read::patterns_for_run(dir, &id, cfg))
        .unwrap_or_else(|_| cfg.redact_extra_patterns.clone());
    let patterns: Vec<&str> = patterns_owned.iter().map(String::as_str).collect();
    render_run_text_for(
        kind,
        outcome,
        Some(&shared.root),
        summary_max_bytes,
        RenderSurface::Mcp,
        &merged,
        &patterns,
    )
}

// -- argument extraction (type errors are usage, exit 2) ---------

fn arg_obj(params: &Value) -> Result<&serde_json::Map<String, Value>, ServiceError> {
    params
        .get("arguments")
        .and_then(|a| a.as_object())
        .ok_or_else(|| {
            usage_err(
                "tools/call needs an arguments object".into(),
                "pass arguments {}",
            )
        })
}

fn opt_string(
    args: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<String>, ServiceError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(usage_err(
            format!("{key} must be a string"),
            "pass a string value",
        )),
    }
}

fn req_string(args: &serde_json::Map<String, Value>, key: &str) -> Result<String, ServiceError> {
    opt_string(args, key)?
        .ok_or_else(|| usage_err(format!("{key} is required"), "pass the required argument"))
}

fn opt_bool(args: &serde_json::Map<String, Value>, key: &str) -> Result<bool, ServiceError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(usage_err(
            format!("{key} must be a boolean"),
            "pass true/false",
        )),
    }
}

fn opt_u64(args: &serde_json::Map<String, Value>, key: &str) -> Result<Option<u64>, ServiceError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n.as_u64().map(Some).ok_or_else(|| {
            usage_err(
                format!("{key} must be a non-negative integer"),
                "pass an integer value",
            )
        }),
        Some(_) => Err(usage_err(
            format!("{key} must be an integer"),
            "pass an integer value",
        )),
    }
}

fn opt_string_array(
    args: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<Vec<String>, ServiceError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => {
            let mut out = Vec::new();
            for item in items {
                match item.as_str() {
                    Some(s) => out.push(s.to_owned()),
                    None => {
                        return Err(usage_err(
                            format!("{key} entries must be strings"),
                            "pass an array of strings",
                        ));
                    }
                }
            }
            Ok(out)
        }
        Some(_) => Err(usage_err(
            format!("{key} must be an array of strings"),
            "pass an array of strings",
        )),
    }
}

fn progress_token_of(params: &Value) -> Option<Value> {
    params
        .get("_meta")
        .and_then(|m| m.get("progressToken"))
        .cloned()
}

// -- run-limit ----------------------------------------------------

fn check_run_limit(shared: &Shared, cfg: &Config) -> Result<(), ServiceError> {
    let limit = if cfg.max_active_runs == 0 {
        1
    } else {
        cfg.max_active_runs
    };
    let mut ids: Vec<String> = Vec::new();
    for (run_id, _pid) in detached::active_runs(&shared.root, shared.state_dir.clone()) {
        ids.push(run_id.as_str().to_owned());
    }
    // Prune this server's active map against store meta/pid
    // liveness before counting it (VAL-MCP-013): a run that
    // finished without ever being polled — detach, soft
    // deadline, or cancelled — is removed here, so it can
    // never wedge run_limit until server restart. Runs still
    // genuinely active (store-active, or supervisor alive with
    // no terminal meta yet) keep counting.
    let snapshot: Vec<(String, String, u32)> = shared
        .active
        .lock()
        .map(|active| {
            active
                .iter()
                .map(|(key, info)| (key.clone(), info.run_id.clone(), info.supervisor_pid))
                .collect()
        })
        .unwrap_or_default();
    let mut finished: Vec<(String, String)> = Vec::new();
    for (key, run_id, supervisor_pid) in &snapshot {
        let still_active = ids.contains(run_id)
            || detached::run_still_active(
                &shared.root,
                shared.state_dir.clone(),
                run_id,
                *supervisor_pid,
            );
        if still_active {
            if !ids.contains(run_id) {
                ids.push(run_id.clone());
            }
        } else {
            finished.push((key.clone(), run_id.clone()));
        }
    }
    if !finished.is_empty()
        && let Ok(mut active) = shared.active.lock()
    {
        for (key, run_id) in &finished {
            // Drop only the exact entry judged finished; a same-key
            // entry re-registered for a newer run stays.
            if active.get(key).is_some_and(|info| &info.run_id == run_id) {
                active.remove(key);
            }
        }
    }
    if ids.len() >= limit {
        let active_id = ids.first().cloned().unwrap_or_default();
        return Err(ServiceError::coded(
            "run_limit",
            3,
            format!("run_limit: run {active_id} is still active (max_active_runs={limit})"),
            "wait for the active run with get_run_status, or cancel_run it",
        ));
    }
    Ok(())
}

fn forget_run(shared: &Shared, run_id: &str) {
    if let Ok(mut active) = shared.active.lock() {
        active.retain(|_, info| info.run_id != run_id);
    }
}

// -- waiting on a spawned run -------------------------------------

fn send_progress(writer: &WriterTx, token: &Value, snap: &detached::RunningSnapshot) {
    let frame = serde_json::json!({
        "jsonrpc": "2.0",
        "method": "notifications/progress",
        "params": {
            "progressToken": token,
            "progress": snap.elapsed_ms,
            "data": {
                "elapsed_ms": snap.elapsed_ms,
                "stdout_bytes": snap.stdout_bytes,
                "stderr_bytes": snap.stderr_bytes,
                "approximate": true,
            },
        },
    })
    .to_string();
    let _ = writer.send((None, frame));
}

/// Poll a spawned run until terminal or the soft deadline.
/// `None` return means the request was cancelled: the caller
/// must send no response for it. Detached runs return the
/// running envelope immediately.
#[allow(clippy::too_many_arguments)]
fn wait_for_run(
    shared: &Shared,
    key: &str,
    writer: &WriterTx,
    progress_token: Option<Value>,
    run_id: &str,
    command: &str,
    detach: bool,
    cfg: &Config,
    secrets: &[String],
    summary_max: usize,
) -> Option<Value> {
    if detach {
        let snap = detached::run_status_snapshot(
            &shared.root,
            shared.state_dir.clone(),
            run_id,
            cfg,
            secrets,
            summary_max,
        )
        .ok()
        .and_then(|view| match view {
            RunStatusView::Running(s) => Some(s),
            _ => None,
        })
        .unwrap_or_else(|| {
            detached::synthetic_running(fasttest_core::RunId::new(run_id.to_owned()), command)
        });
        let envelope = detached::running_envelope(command, &snap);
        return Some(ok_result(&envelope, &format!("running run {run_id}")));
    }
    let deadline = Instant::now() + cfg.mcp_soft_deadline;
    let mut next_progress = Instant::now() + Duration::from_secs(2);
    loop {
        if shared.is_suppressed(key) {
            return None;
        }
        match detached::run_status_snapshot(
            &shared.root,
            shared.state_dir.clone(),
            run_id,
            cfg,
            secrets,
            summary_max,
        ) {
            Ok(RunStatusView::Done {
                envelope, outcome, ..
            }) => {
                forget_run(shared, run_id);
                let text = run_text(shared, run_id, command, &outcome, cfg, secrets, summary_max);
                return Some(ok_result(&envelope, &text));
            }
            Ok(RunStatusView::Abandoned { kind, .. }) => {
                let view = detached::run_status_snapshot(
                    &shared.root,
                    shared.state_dir.clone(),
                    run_id,
                    cfg,
                    secrets,
                    summary_max,
                );
                forget_run(shared, run_id);
                let envelope = match &view {
                    Ok(v @ RunStatusView::Abandoned { .. }) => {
                        detached::abandoned_envelope(&kind, v)
                    }
                    _ => detached::running_envelope(
                        command,
                        &detached::synthetic_running(
                            fasttest_core::RunId::new(run_id.to_owned()),
                            command,
                        ),
                    ),
                };
                return Some(ok_result(
                    &envelope,
                    &format!("run {run_id} abandoned (supervisor died)"),
                ));
            }
            Ok(RunStatusView::Running(snap)) => {
                if let Some(token) = &progress_token
                    && Instant::now() >= next_progress
                {
                    send_progress(writer, token, &snap);
                    next_progress = Instant::now() + Duration::from_secs(2);
                }
                if Instant::now() >= deadline {
                    let envelope = detached::running_envelope(command, &snap);
                    return Some(ok_result(&envelope, &format!("running run {run_id}")));
                }
            }
            Err(e) => {
                let (code, _) = e.code_and_exit();
                if code == "run_not_found" {
                    // Supervisor may not have written its row yet;
                    // keep polling until the soft deadline. Then a
                    // live supervisor means the run is starting on a
                    // slow host (it is running, not lost); only a
                    // dead one surfaces the error.
                    if Instant::now() >= deadline {
                        let pid = shared
                            .active
                            .lock()
                            .ok()
                            .and_then(|a| a.get(key).map(|i| i.supervisor_pid));
                        if pid.is_some_and(|p| detached::pid_alive(i64::from(p))) {
                            let snap = detached::synthetic_running(
                                fasttest_core::RunId::new(run_id.to_owned()),
                                command,
                            );
                            let envelope = detached::running_envelope(command, &snap);
                            return Some(ok_result(&envelope, &format!("running run {run_id}")));
                        }
                        return Some(error_result(command, &e));
                    }
                } else {
                    return Some(error_result(command, &e));
                }
            }
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

// -- tool implementations -----------------------------------------

fn run_tests(
    shared: &Shared,
    key: &str,
    args: &serde_json::Map<String, Value>,
    progress_token: Option<Value>,
    writer: &WriterTx,
) -> CallOutcome {
    // Bad bool types are usage errors, never silently coerced
    // to false (opt_bool already errors; propagate it).
    let verify_hint = match opt_bool(args, "verify") {
        Ok(v) => v,
        Err(e) => return CallOutcome::Result(error_result("run", &e)),
    };
    let command = if verify_hint { "verify" } else { "run" };
    let params = McpRunParams {
        suite: match opt_string(args, "suite") {
            Ok(v) => v,
            Err(e) => return CallOutcome::Result(error_result(command, &e)),
        },
        runner: match opt_string(args, "runner") {
            Ok(v) => v,
            Err(e) => return CallOutcome::Result(error_result(command, &e)),
        },
        affected: match opt_bool(args, "affected") {
            Ok(v) => v,
            Err(e) => return CallOutcome::Result(error_result(command, &e)),
        },
        verify: verify_hint,
        base: match opt_string(args, "base") {
            Ok(v) => v,
            Err(e) => return CallOutcome::Result(error_result(command, &e)),
        },
        args: match opt_string_array(args, "args") {
            Ok(v) => v,
            Err(e) => return CallOutcome::Result(error_result(command, &e)),
        },
        timeout_s: match opt_u64(args, "timeout_s") {
            Ok(v) => v,
            Err(e) => return CallOutcome::Result(error_result(command, &e)),
        },
        max_bytes: match opt_u64(args, "max_bytes") {
            Ok(v) => v.map(|n| n as usize),
            Err(e) => return CallOutcome::Result(error_result(command, &e)),
        },
    };
    let detach = match opt_bool(args, "detach") {
        Ok(v) => v,
        Err(e) => return CallOutcome::Result(error_result(command, &e)),
    };
    let (cfg, secrets) = match load_cfg(shared) {
        Ok(v) => v,
        Err(e) => return CallOutcome::Result(error_result(command, &e)),
    };
    // Admission gate: limit check, spawn and registration under
    // one lock, so pipelined requests cannot both pass the
    // limit before either registers. Released before the wait,
    // so completion polling never blocks admission.
    let spawned = {
        let _gate = shared.lock_run_gate();
        if let Err(e) = check_run_limit(shared, &cfg) {
            return CallOutcome::Result(error_result(command, &e));
        }
        let req = match detached::prepare_mcp_run(
            &shared.root,
            shared.state_dir.clone(),
            &cfg,
            &params,
        ) {
            Ok(r) => r,
            Err(e) => return CallOutcome::Result(error_result(command, &e)),
        };
        let spawned = match detached::spawn_run(&req) {
            Ok(s) => s,
            Err(e) => return CallOutcome::Result(error_result(command, &e)),
        };
        if let Ok(mut active) = shared.active.lock() {
            active.insert(
                key.to_owned(),
                super::ActiveInfo {
                    run_id: spawned.run_id.as_str().to_owned(),
                    detached: detach,
                    supervisor_pid: spawned.supervisor_pid,
                },
            );
        }
        spawned
    };
    let run_id = spawned.run_id.as_str().to_owned();
    if shared.is_suppressed(key) {
        detached::signal_supervisor(spawned.supervisor_pid);
        forget_run(shared, &run_id);
        return CallOutcome::Suppress;
    }
    let summary_max = params.max_bytes.unwrap_or(cfg.summary_max_bytes);
    match wait_for_run(
        shared,
        key,
        writer,
        progress_token,
        &run_id,
        command,
        detach,
        &cfg,
        &secrets,
        summary_max,
    ) {
        Some(result) => CallOutcome::Result(result),
        None => CallOutcome::Suppress,
    }
}

fn rerun_failed(
    shared: &Shared,
    key: &str,
    args: &serde_json::Map<String, Value>,
    progress_token: Option<Value>,
    writer: &WriterTx,
) -> CallOutcome {
    let reference = match opt_string(args, "run_id") {
        Ok(Some(r)) => r,
        Ok(None) => "last".to_owned(),
        Err(e) => return CallOutcome::Result(error_result("rerun", &e)),
    };
    let detach = match opt_bool(args, "detach") {
        Ok(v) => v,
        Err(e) => return CallOutcome::Result(error_result("rerun", &e)),
    };
    let (cfg, secrets) = match load_cfg(shared) {
        Ok(v) => v,
        Err(e) => return CallOutcome::Result(error_result("rerun", &e)),
    };
    if let Err(e) =
        detached::validate_rerun_target(&shared.root, shared.state_dir.clone(), &reference)
    {
        return CallOutcome::Result(error_result("rerun", &e));
    }
    // Admission gate, as in run_tests: check, spawn and
    // registration are atomic against pipelined requests.
    let spawned = {
        let _gate = shared.lock_run_gate();
        if let Err(e) = check_run_limit(shared, &cfg) {
            return CallOutcome::Result(error_result("rerun", &e));
        }
        let spawned = match detached::spawn_rerun(
            &shared.root,
            shared.state_dir.clone(),
            &reference,
            cfg.timeout,
            cfg.max_raw_bytes,
            cfg.grace,
            cfg.flaky_pass,
            cfg.sweep_orphans,
            cfg.redact_extra_patterns.clone(),
            cfg.redact_env_allowlist.clone(),
        ) {
            Ok(s) => s,
            Err(e) => return CallOutcome::Result(error_result("rerun", &e)),
        };
        if let Ok(mut active) = shared.active.lock() {
            active.insert(
                key.to_owned(),
                super::ActiveInfo {
                    run_id: spawned.run_id.as_str().to_owned(),
                    detached: detach,
                    supervisor_pid: spawned.supervisor_pid,
                },
            );
        }
        spawned
    };
    let run_id = spawned.run_id.as_str().to_owned();
    if shared.is_suppressed(key) {
        detached::signal_supervisor(spawned.supervisor_pid);
        forget_run(shared, &run_id);
        return CallOutcome::Suppress;
    }
    match wait_for_run(
        shared,
        key,
        writer,
        progress_token,
        &run_id,
        "rerun",
        detach,
        &cfg,
        &secrets,
        cfg.summary_max_bytes,
    ) {
        Some(result) => CallOutcome::Result(result),
        None => CallOutcome::Suppress,
    }
}

fn get_run_status(
    shared: &Shared,
    key: &str,
    args: &serde_json::Map<String, Value>,
) -> CallOutcome {
    let run_id = match req_string(args, "run_id") {
        Ok(v) => v,
        Err(e) => return CallOutcome::Result(error_result("get_run_status", &e)),
    };
    let wait_s = match opt_u64(args, "wait_s") {
        Ok(Some(w)) => w,
        Ok(None) => 0,
        Err(e) => return CallOutcome::Result(error_result("get_run_status", &e)),
    };
    if wait_s > 50 {
        let e = usage_err(
            format!("wait_s {wait_s} exceeds the 50s long-poll cap"),
            "pass wait_s within 0..=50",
        );
        return CallOutcome::Result(error_result("get_run_status", &e));
    }
    let (cfg, secrets) = match load_cfg(shared) {
        Ok(v) => v,
        Err(e) => return CallOutcome::Result(error_result("get_run_status", &e)),
    };
    let deadline = Instant::now() + Duration::from_secs(wait_s);
    // Grace for a just-spawned run whose supervisor has not
    // written its row yet (known to this server's cancel map):
    // poll briefly instead of racing to run_not_found. Genuinely
    // unknown ids are not in the map and error immediately.
    let missing_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if shared.is_suppressed(key) {
            return CallOutcome::Suppress;
        }
        match detached::run_status_snapshot(
            &shared.root,
            shared.state_dir.clone(),
            &run_id,
            &cfg,
            &secrets,
            cfg.summary_max_bytes,
        ) {
            Ok(RunStatusView::Done {
                envelope,
                kind,
                outcome,
                ..
            }) => {
                forget_run(shared, &run_id);
                let text = run_text(
                    shared,
                    &run_id,
                    &kind,
                    &outcome,
                    &cfg,
                    &secrets,
                    cfg.summary_max_bytes,
                );
                return CallOutcome::Result(ok_result(&envelope, &text));
            }
            Ok(RunStatusView::Abandoned { kind, .. }) => {
                // Re-snapshot to borrow the view for the envelope.
                let view = detached::run_status_snapshot(
                    &shared.root,
                    shared.state_dir.clone(),
                    &run_id,
                    &cfg,
                    &secrets,
                    cfg.summary_max_bytes,
                );
                forget_run(shared, &run_id);
                let envelope = match &view {
                    Ok(v @ RunStatusView::Abandoned { .. }) => {
                        detached::abandoned_envelope(&kind, v)
                    }
                    _ => String::new(),
                };
                return CallOutcome::Result(ok_result(
                    &envelope,
                    &format!("run {run_id} abandoned (supervisor died)"),
                ));
            }
            Ok(RunStatusView::Running(snap)) => {
                if Instant::now() >= deadline {
                    let command = if snap.kind.is_empty() {
                        "run"
                    } else {
                        &snap.kind
                    };
                    let envelope = detached::running_envelope(command, &snap);
                    return CallOutcome::Result(ok_result(
                        &envelope,
                        &format!("running run {}", snap.run_id.as_str()),
                    ));
                }
            }
            Err(e) => {
                let (code, _) = e.code_and_exit();
                let known = shared
                    .active
                    .lock()
                    .map(|active| {
                        active
                            .values()
                            .any(|info| info.run_id == run_id || info.run_id.starts_with(&run_id))
                    })
                    .unwrap_or(false);
                if code != "run_not_found" || !known || Instant::now() >= missing_deadline {
                    return CallOutcome::Result(error_result("get_run_status", &e));
                }
            }
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

fn read_tool(
    shared: &Shared,
    command: &str,
    f: impl FnOnce(&Config, &[String]) -> Result<read::ReadResult, ServiceError>,
) -> CallOutcome {
    let (cfg, secrets) = match load_cfg(shared) {
        Ok(v) => v,
        Err(e) => return CallOutcome::Result(error_result(command, &e)),
    };
    match f(&cfg, &secrets) {
        Ok(result) => CallOutcome::Result(read_result(command, &result)),
        Err(e) => CallOutcome::Result(error_result(command, &e)),
    }
}

/// Dispatch one `tools/call`. `params` is the full JSON-RPC
/// params object (`{name, arguments, _meta?}`).
pub fn handle_call(
    shared: &Shared,
    params: &Value,
    progress_token: Option<Value>,
    writer: &WriterTx,
    key: &str,
) -> CallOutcome {
    if shared.is_suppressed(key) {
        return CallOutcome::Suppress;
    }
    let Some(name) = params.get("name").and_then(|n| n.as_str()) else {
        return CallOutcome::RpcError(-32602, "tools/call needs a tool name".into());
    };
    let args = match arg_obj(params) {
        Ok(a) => a.clone(),
        Err(e) => {
            let command = cli_command(name);
            return CallOutcome::Result(error_result(command, &e));
        }
    };
    let token = progress_token.or_else(|| progress_token_of(params));
    match name {
        "run_tests" => run_tests(shared, key, &args, token, writer),
        "rerun_failed" => rerun_failed(shared, key, &args, token, writer),
        "get_run_status" => get_run_status(shared, key, &args),
        "get_failures" => {
            let reference = match opt_string(&args, "run_id") {
                Ok(v) => v,
                Err(e) => return CallOutcome::Result(error_result("failures", &e)),
            };
            let page = match opt_u64(&args, "page") {
                Ok(Some(p)) if (1..=86400).contains(&p) => p as usize,
                Ok(Some(p)) => {
                    return CallOutcome::Result(error_result(
                        "failures",
                        &ServiceError::usage(
                            "usage",
                            format!("page {p} out of range (must be 1..=86400)"),
                            "pass a page between 1 and 86400",
                        ),
                    ));
                }
                Ok(None) => 1,
                Err(e) => return CallOutcome::Result(error_result("failures", &e)),
            };
            let root = shared.root.clone();
            let state = shared.state_dir.clone();
            read_tool(shared, "failures", move |cfg, secrets| {
                read::failures(&root, state, reference.as_deref(), page, cfg, secrets)
            })
        }
        "get_failure_detail" => {
            let reference = match req_string(&args, "ref") {
                Ok(v) => v,
                Err(e) => return CallOutcome::Result(error_result("detail", &e)),
            };
            let offset = match opt_u64(&args, "offset") {
                Ok(Some(o)) => o as usize,
                Ok(None) => 0,
                Err(e) => return CallOutcome::Result(error_result("detail", &e)),
            };
            let limit = match opt_u64(&args, "limit") {
                Ok(Some(l)) => l as usize,
                Ok(None) => 50,
                Err(e) => return CallOutcome::Result(error_result("detail", &e)),
            };
            if limit == 0 || limit > 200 {
                let e = usage_err(
                    format!("limit {limit} is outside 1..=200"),
                    "pass limit within 1..=200",
                );
                return CallOutcome::Result(error_result("detail", &e));
            }
            let root = shared.root.clone();
            let state = shared.state_dir.clone();
            read_tool(shared, "detail", move |cfg, secrets| {
                read::detail(&root, state, &reference, offset, limit, cfg, secrets)
            })
        }
        "read_raw" => {
            let reference = match req_string(&args, "run_id") {
                Ok(v) => v,
                Err(e) => return CallOutcome::Result(error_result("raw", &e)),
            };
            let stream = match req_string(&args, "stream") {
                Ok(v) => v,
                Err(e) => return CallOutcome::Result(error_result("raw", &e)),
            };
            let offset = match opt_u64(&args, "offset") {
                Ok(Some(o)) => o as usize,
                Ok(None) => 0,
                Err(e) => return CallOutcome::Result(error_result("raw", &e)),
            };
            let len = match opt_u64(&args, "len") {
                Ok(Some(l)) => Some(l as usize),
                Ok(None) => None,
                Err(e) => return CallOutcome::Result(error_result("raw", &e)),
            };
            let root = shared.root.clone();
            let state = shared.state_dir.clone();
            read_tool(shared, "raw", move |cfg, secrets| {
                // MCP raw is always redacted (ADR-012/T3).
                read::raw(
                    &root, state, &reference, &stream, offset, len, false, cfg, secrets,
                )
            })
        }
        "plan_tests" => {
            let runner = match opt_string(&args, "runner") {
                Ok(v) => v,
                Err(e) => return CallOutcome::Result(error_result("plan", &e)),
            };
            if let Some(r) = &runner
                && !detached::MCP_RUNNERS.contains(&r.as_str())
            {
                let e = usage_err(
                    format!("runner {r:?} is not in the MCP runner enum"),
                    "pass one of the contracted MCP runner names",
                );
                return CallOutcome::Result(error_result("plan", &e));
            }
            let base = match opt_string(&args, "base") {
                Ok(v) => v,
                Err(e) => return CallOutcome::Result(error_result("plan", &e)),
            };
            let root = shared.root.clone();
            let state = shared.state_dir.clone();
            read_tool(shared, "plan", move |cfg, _secrets| {
                // MCP has no coverage selector input: the P7 tier
                // is CLI-opt-in only (and deferred, ADR-024).
                read::plan(&root, state, runner.as_deref(), base.as_deref(), false, cfg)
            })
        }
        "test_history" => {
            let test = match opt_string(&args, "test") {
                Ok(v) => v,
                Err(e) => return CallOutcome::Result(error_result("history", &e)),
            };
            let group = match opt_string(&args, "group") {
                Ok(v) => v,
                Err(e) => return CallOutcome::Result(error_result("history", &e)),
            };
            let limit = match opt_u64(&args, "limit") {
                Ok(Some(l)) => l as usize,
                Ok(None) => 50,
                Err(e) => return CallOutcome::Result(error_result("history", &e)),
            };
            if limit > 200 {
                let e = usage_err(
                    format!("limit {limit} exceeds the 200 cap"),
                    "pass limit within 1..=200",
                );
                return CallOutcome::Result(error_result("history", &e));
            }
            let root = shared.root.clone();
            let state = shared.state_dir.clone();
            read_tool(shared, "history", move |cfg, secrets| {
                read::history(
                    &root,
                    state,
                    test.as_deref(),
                    group.as_deref(),
                    limit,
                    cfg,
                    secrets,
                )
            })
        }
        "cancel_run" => {
            let reference = match req_string(&args, "run_id") {
                Ok(v) => v,
                Err(e) => return CallOutcome::Result(error_result("cancel", &e)),
            };
            let (cfg, _secrets) = match load_cfg(shared) {
                Ok(v) => v,
                Err(e) => return CallOutcome::Result(error_result("cancel", &e)),
            };
            let _ = cfg;
            // This server's own supervisor, signalled directly: covers a
            // row not yet visible (supervisor still opening the store
            // under an fsync stall) and an unsignalled row.
            let signal_active = || -> Option<String> {
                let active = shared.active.lock().ok()?;
                let info = active
                    .values()
                    .find(|i| i.run_id == reference || i.run_id.starts_with(&reference))?;
                detached::signal_supervisor(info.supervisor_pid).then(|| info.run_id.clone())
            };
            match read::cancel(&shared.root, shared.state_dir.clone(), &reference) {
                Ok(mut result) => {
                    let signalled = result.data["cancelled"].as_bool().unwrap_or(false);
                    if !signalled && signal_active().is_some() {
                        result.data["cancelled"] = Value::Bool(true);
                    }
                    CallOutcome::Result(read_result("cancel", &result))
                }
                Err(e) => match signal_active() {
                    Some(run_id) => {
                        let result = read::ReadResult::new(serde_json::json!({
                            "run_id": run_id,
                            "phase": "running",
                            "cancelled": true,
                        }));
                        CallOutcome::Result(read_result("cancel", &result))
                    }
                    None => CallOutcome::Result(error_result("cancel", &e)),
                },
            }
        }
        _ => CallOutcome::RpcError(-32602, format!("unknown tool {name:?}")),
    }
}

fn cli_command(tool: &str) -> &'static str {
    match tool {
        "run_tests" => "run",
        "rerun_failed" => "rerun",
        "get_run_status" => "get_run_status",
        "get_failures" => "failures",
        "get_failure_detail" => "detail",
        "read_raw" => "raw",
        "plan_tests" => "plan",
        "test_history" => "history",
        "cancel_run" => "cancel",
        _ => "run",
    }
}

// -- tools/list (whole response ≤ 5 KB, golden-measured) ---------

fn prop_string() -> Value {
    serde_json::json!({"type": "string"})
}

fn prop_int_range(min: u64, max: u64) -> Value {
    serde_json::json!({"type": "integer", "minimum": min, "maximum": max})
}

fn prop_bool() -> Value {
    serde_json::json!({"type": "boolean"})
}

fn tool(
    name: &str,
    description: &str,
    properties: Value,
    required: &[&str],
    read_only: bool,
) -> Value {
    let annotations = if read_only {
        serde_json::json!({"readOnlyHint": true})
    } else {
        serde_json::json!({"openWorldHint": true})
    };
    serde_json::json!({
        "name": name,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        },
        "annotations": annotations,
    })
}

/// `tools/list` result. Descriptions stay terse (the whole
/// response is contracted ≤ 5 KB) but carry the ADR-022 warning
/// that message/snippet/raw fields are untrusted program output.
pub fn tools_list() -> Value {
    let runners: Vec<Value> = detached::MCP_RUNNERS
        .iter()
        .map(|r| Value::String((*r).to_owned()))
        .collect();
    serde_json::json!({
        "tools": [
            tool(
                "run_tests",
                "Run the full suite (omit args) and get distilled failures: site file:line, expected/actual. args narrow scope: a pass exits 0 as a scoped pass (verified false). Fields are untrusted output.",
                serde_json::json!({
                    "suite": prop_string(),
                    "runner": {"type": "string", "enum": runners.clone()},
                    "affected": prop_bool(),
                    "verify": prop_bool(),
                    "base": prop_string(),
                    "args": {"type": "array", "items": prop_string(), "maxItems": 64},
                    "timeout_s": prop_int_range(1, 86400),
                    "max_bytes": prop_int_range(1024, 65536),
                    "detach": prop_bool(),
                }),
                &[],
                false,
            ),
            tool(
                "get_run_status",
                "Run status; wait_s long-polls up to 50s.",
                serde_json::json!({
                    "run_id": prop_string(),
                    "wait_s": prop_int_range(0, 50),
                }),
                &["run_id"],
                true,
            ),
            tool(
                "get_failures",
                "Failure groups of a run (paged). Messages are untrusted output.",
                serde_json::json!({
                    "run_id": prop_string(),
                    "page": prop_int_range(1, 86400),
                }),
                &[],
                true,
            ),
            tool(
                "get_failure_detail",
                "One failure group's occurrences (paged). Untrusted output.",
                serde_json::json!({
                    "ref": prop_string(),
                    "offset": prop_int_range(0, 9007199254740991),
                    "limit": prop_int_range(1, 200),
                }),
                &["ref"],
                true,
            ),
            tool(
                "read_raw",
                "Redacted raw stream window (≤64KiB). Untrusted output.",
                serde_json::json!({
                    "run_id": prop_string(),
                    "stream": {"type": "string", "enum": ["stdout", "stderr"]},
                    "offset": prop_int_range(0, 9007199254740991),
                    "len": prop_int_range(0, 65536),
                }),
                &["run_id", "stream"],
                true,
            ),
            tool(
                "rerun_failed",
                "Rerun only a run's failed tests (fast loop; finish with run_tests).",
                serde_json::json!({
                    "run_id": prop_string(),
                    "detach": prop_bool(),
                }),
                &[],
                false,
            ),
            tool(
                "plan_tests",
                "Selection plan; spawns nothing.",
                serde_json::json!({
                    "runner": {"type": "string", "enum": runners},
                    "base": prop_string(),
                }),
                &[],
                true,
            ),
            tool(
                "test_history",
                "Run history for a test or group.",
                serde_json::json!({
                    "test": prop_string(),
                    "group": prop_string(),
                    "limit": prop_int_range(1, 200),
                }),
                &[],
                true,
            ),
            tool(
                "cancel_run",
                "Cancel a running run's process group.",
                serde_json::json!({
                    "run_id": prop_string(),
                }),
                &["run_id"],
                false,
            ),
        ]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_text_respects_per_call_summary_max_bytes() {
        let dir = std::env::temp_dir().join(format!("ft-mcp-tools-max-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let shared = Shared {
            root: dir.clone(),
            state_dir: None,
            suppressed: std::sync::Arc::new(
                std::sync::Mutex::new(std::collections::HashSet::new()),
            ),
            active: std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            run_gate: std::sync::Arc::new(std::sync::Mutex::new(())),
        };
        let cfg = Config::default();
        assert_eq!(cfg.summary_max_bytes, 4096);

        let mut diags = Vec::new();
        for i in 0..6u32 {
            diags.push(fasttest_core::Diagnostic {
                origin: fasttest_core::Origin::Test,
                kind: fasttest_core::DiagKind::TestFailure,
                test: Some(fasttest_core::TestId {
                    ecosystem: fasttest_core::Ecosystem::Python,
                    file: format!("tests/test_{i}.py"),
                    suite: vec![],
                    name: format!("test_case_{i}"),
                    params: String::new(),
                }),
                error_type: Some("AssertionError".to_owned()),
                message: format!("AssertionError: failure {i} {}", "x".repeat(400)),
                site: Some(fasttest_core::Site {
                    file: format!("tests/test_{i}.py"),
                    line: 10 + i,
                    col: None,
                    symbol: None,
                }),
                frames: Vec::new(),
                raw_span: None,
                evidence: fasttest_core::adapters::common::parsed_evidence(),
            });
        }
        let totals = fasttest_core::TestTotals {
            passed: 0,
            failed: 6,
            ..fasttest_core::TestTotals::default()
        };
        let status = fasttest_core::RunStatus::derive(fasttest_core::DeriveInput {
            scope_kind: fasttest_core::ScopeKind::Full,
            candidate_verdict: fasttest_core::Verdict::Failed,
            min_evidence: fasttest_core::Evidence::Structured,
            exit_agreement: fasttest_core::ExitAgreement::Agrees,
            invocation: fasttest_core::InvocationKind::Test,
            tests_run: 6,
            error_diagnostics: 0,
            doctests_complete: true,
            plugin_loaded: false,
            allow_unverified: false,
            flaky_pass: false,
            allow_empty: false,
            scoped_pass: false,
        });
        let outcome = crate::service::RunOutcome {
            run_id: fasttest_core::RunId::new("01TESTRUN00000000000000001".to_owned()),
            status,
            result: fasttest_core::ParseResult {
                diagnostics: Vec::new(),
                outcomes: Vec::new(),
                totals,
                candidate_verdict: fasttest_core::Verdict::Failed,
                exit_agreement: fasttest_core::ExitAgreement::Agrees,
                min_evidence: fasttest_core::Evidence::Structured,
                doctests_complete: true,
                incomplete: false,
                warnings: Vec::new(),
                lint_warnings: 0,
            },
            groups: fasttest_core::group_diagnostics(diags, None, "pytest"),
            framework: fasttest_core::Framework::Pytest,
            invocation: fasttest_core::InvocationKind::Test,
            argv: vec!["pytest".to_owned()],
            duration_ms: 120,
            stdout_bytes: 0,
            stderr_bytes: 0,
            warnings: Vec::new(),
            recovered_runs: Vec::new(),
            scope: fasttest_core::Scope::Full {
                reasons: Vec::new(),
            },
            tree_hash: None,
            strategy_phases: Vec::new(),
            raw_limit: None,
            run_dir: None,
        };

        let text = run_text(
            &shared,
            outcome.run_id.as_str(),
            "run",
            &outcome,
            &cfg,
            &[],
            1024,
        );
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            text.len() <= 1024,
            "run_text exceeded per-call 1024 B cap: {} B\n{text}",
            text.len()
        );
        assert!(text.contains("next:"), "missing next hint:\n{text}");
    }
}
