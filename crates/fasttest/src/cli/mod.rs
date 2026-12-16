//! CLI front end (calls only `service` and `config` — the
//! verify.sh boundary gate forbids direct store/exec imports).
//! Parses CONTRACTS §1 flags, resolves root/config/runner, and
//! renders envelopes (JSON) or text. All execution and queries go
//! through `crate::service`.

pub mod help;
pub mod parse;

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

use fasttest_core::{Framework, InvocationKind, Scope};

use crate::adapters::{Detection, DetectionKind, ManifestSnapshot, by_framework, detect_any};
use crate::config::{self, CliOverrides, Config};
use crate::service::render::render_json;
use crate::service::{
    ReadResult, RerunRequest, RunOutcome, RunRequest, ServiceError, build_detection,
    detect_framework_from_root, explain, explain_plan, framework_of_runner,
    infer_framework_from_args, read, user_filtered,
};
use parse::{ParseOutcome, Parsed};

fn print_stdout(s: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{s}");
}

fn print_stderr(s: &str) {
    let mut err = std::io::stderr().lock();
    let _ = writeln!(err, "{s}");
}

fn print_bytes(bytes: &[u8]) {
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(bytes);
    let _ = out.flush();
}

/// Print a CONTRACTS §2 error envelope (JSON) or text line; returns exit.
fn print_error(command: &str, json: bool, quiet: bool, err: &ServiceError) -> i32 {
    let (code, exit) = err.code_and_exit();
    if json {
        print_stdout(&crate::service::render::render_error_envelope(command, err));
    } else if !quiet {
        print_stderr(&format!("error[{}]: {}", code, err.message()));
        if !err.hint().is_empty() {
            print_stderr(&format!("hint: {}", err.hint()));
        }
    }
    i32::from(exit)
}

fn print_read_result(command: &str, parsed: &Parsed, result: &ReadResult) {
    if command == "export" {
        // The JSONL sink payload IS the output (file or stdout),
        // with or without --json; --out handling lives in
        // dispatch_read via payload_bytes.
        if let Some(bytes) = &result.payload_bytes {
            print_bytes(bytes);
        }
        return;
    }
    if parsed.json {
        print_stdout(&crate::service::render::render_read_envelope(
            command, result,
        ));
        return;
    }
    if parsed.quiet {
        return;
    }
    if command == "raw" {
        if let Some(bytes) = &result.payload_bytes {
            print_bytes(bytes);
        }
        return;
    }
    print_stdout(&crate::service::render::render_read_text(command, result));
}

fn print_run_text(
    command: &str,
    outcome: &RunOutcome,
    root: &Path,
    parsed: &Parsed,
    summary_max_bytes: usize,
    secrets: &[String],
    patterns: &[&str],
) {
    if parsed.quiet && !parsed.json {
        return;
    }
    let text = crate::service::render::render_run_text_for(
        command,
        outcome,
        Some(root),
        summary_max_bytes,
        crate::service::render::RenderSurface::Cli,
        secrets,
        patterns,
    );
    if !text.is_empty() {
        print_stdout(&text);
    }
}

/// Handle a run-family outcome (run/verify/wrap/rerun).
fn emit_outcome(
    command: &str,
    parsed: &Parsed,
    outcome: &RunOutcome,
    root: &Path,
    cfg: &Config,
    secrets: &[String],
) -> i32 {
    let code = i32::from(outcome.status.exit_code());
    // Merge the producing run's recorded secrets and patterns: a
    // `rerun` (or a detached read) renders from a process that may
    // not carry the parent run's environment or config (T3).
    let dir = crate::service::read::resolve_dir(root, parsed.state_dir.clone());
    let secrets: Vec<String> = match &dir {
        Ok(dir) => crate::service::read::secrets_for_run(dir, &outcome.run_id, secrets),
        Err(_) => secrets.to_vec(),
    };
    let patterns_owned: Vec<String> = match &dir {
        Ok(dir) => crate::service::read::patterns_for_run(dir, &outcome.run_id, cfg),
        Err(_) => cfg.redact_extra_patterns.clone(),
    };
    let patterns: Vec<&str> = patterns_owned.iter().map(String::as_str).collect();
    if parsed.json {
        print_stdout(&render_json(
            outcome,
            root,
            cfg.summary_max_bytes,
            command,
            &secrets,
            &patterns,
        ));
    } else {
        print_run_text(
            command,
            outcome,
            root,
            parsed,
            cfg.summary_max_bytes,
            &secrets,
            &patterns,
        );
    }
    code
}

/// Assemble the RunRequest for run/verify/wrap.
fn build_run_request(
    parsed: &Parsed,
    root: PathBuf,
    cfg: &Config,
) -> Result<RunRequest, ServiceError> {
    let command = parsed.command.as_str();
    let is_verify = command == "verify";
    let extra_warnings: Vec<String> = Vec::new();
    let (adapter, detection, user_args, scope, scope_key) = if command == "wrap" {
        let Some(adapter) = by_framework(Framework::Generic) else {
            return Err(ServiceError::coded(
                "internal",
                6,
                "generic adapter missing",
                "",
            ));
        };
        let detection = Detection {
            kind: DetectionKind::Exact,
            framework: Framework::Generic,
            invocation: InvocationKind::Build,
            subcommand: "wrap".to_owned(),
            args_from: 1,
            prefix: parsed
                .runner_args
                .first()
                .map(|a| vec![a.clone()])
                .unwrap_or_default(),
        };
        (
            adapter,
            detection,
            parsed.runner_args.clone(),
            Scope::Wrap,
            None,
        )
    } else if let Some(suite_name) = &parsed.suite {
        let Some(argv) = cfg.suites.get(suite_name) else {
            return Err(ServiceError::usage(
                "suite_not_found",
                format!("suite {suite_name:?} is not defined in fasttest.toml"),
                "define [suites.<name>] argv in fasttest.toml, or pass --runner",
            ));
        };
        let argv_os: Vec<OsString> = argv.iter().map(OsString::from).collect();
        let snapshot = ManifestSnapshot { root: root.clone() };
        let detection = detect_any(&argv_os, &snapshot).ok_or_else(|| {
            ServiceError::usage(
                "suite_not_found",
                format!("suite {suite_name:?} has an empty argv"),
                "define [suites.<name>] argv in fasttest.toml",
            )
        })?;
        let Some(adapter) = by_framework(detection.framework) else {
            return Err(ServiceError::usage(
                "runner_not_detected",
                format!("suite {suite_name:?} uses an unregistered runner"),
                "suites must invoke a registered runner",
            ));
        };
        let args: Vec<OsString> = argv_os
            .iter()
            .skip(detection.args_from.min(argv_os.len()))
            .cloned()
            .collect();
        let is_generic = detection.framework == Framework::Generic;
        let scope = if is_generic {
            Scope::Wrap
        } else {
            Scope::full_plain()
        };
        (
            adapter,
            detection,
            args,
            scope,
            Some(format!("suite:{suite_name}")),
        )
    } else {
        let framework = match &parsed.runner {
            Some(name) => {
                if name == "generic" {
                    return Err(ServiceError::usage(
                        "usage",
                        "generic is CLI-only via `fasttest wrap -- <argv...>`",
                        "use fasttest wrap for ad-hoc commands",
                    ));
                }
                framework_of_runner(name).ok_or_else(|| {
                    ServiceError::usage(
                        "runner_not_detected",
                        format!("runner {name:?} is not a registered runner (cargo|nextest|igl|pytest|vitest|jest|go|tsc|eslint|ruff|clippy|maven|gradle|dotnet|playwright)"),
                        "pass a registered --runner name",
                    )
                })?
            }
            None => match infer_framework_from_args(&parsed.runner_args) {
                Some(fw) => fw,
                None => detect_framework_from_root(&root, cfg)?,
            },
        };
        let Some(adapter) = by_framework(framework) else {
            return Err(ServiceError::usage(
                "runner_not_detected",
                format!("runner {framework:?} is not registered"),
                "pass --runner cargo|nextest|igl|pytest|vitest|jest|go|tsc|eslint|ruff|clippy|maven|gradle|dotnet|playwright",
            ));
        };
        let (detection, args) = build_detection(framework, &parsed.runner_args);
        let scope = if parsed.affected || parsed.select.is_some() {
            // ADR-009 selection runs inside service::run (shared
            // with plan/--explain/MCP); placeholder until then.
            // --select=coverage follows the same path (P7 deferred
            // tier always resolves to Full inside the service).
            Scope::Affected {
                reasons: Vec::new(),
                tier: None,
                selected: Vec::new(),
            }
        } else if parsed.strategy.is_some() {
            // --strategy failed-first (P6): service::run executes
            // rerun -> affected -> full; the placeholder scope
            // here is full because the composite's final scope is
            // full (the service recomputes per phase).
            Scope::full_plain()
        } else if user_filtered(framework, &args) {
            Scope::Filtered
        } else {
            Scope::full_plain()
        };
        (adapter, detection, args, scope, None)
    };
    // Config-registered runner args (file layer) precede CLI trailing args.
    let mut merged_args: Vec<OsString> = Vec::new();
    if command != "wrap" {
        let fw_name = serde_json::to_string(&adapter.framework()).unwrap_or_default();
        let fw_key = fw_name.trim_matches('"');
        if parsed.suite.is_none()
            && let Some(extra) = cfg.runner_args.get(fw_key)
        {
            merged_args.extend(extra.iter().map(OsString::from));
        }
    }
    merged_args.extend(user_args);

    let mut req = RunRequest::new(adapter, detection, root);
    req.state_dir = parsed.state_dir.clone();
    req.user_args = merged_args;
    req.timeout = cfg.timeout;
    req.max_raw_bytes = cfg.max_raw_bytes;
    req.verify = is_verify;
    req.kind = command.to_owned();
    req.scope = scope;
    req.scope_key = scope_key;
    req.allow_unverified = parsed.allow_unverified;
    req.flaky_pass = cfg.flaky_pass;
    req.allow_empty = parsed.allow_empty;
    req.no_cache = parsed.no_cache;
    req.no_doctests = parsed.no_doctests;
    req.idle_timeout = parsed.idle_timeout;
    req.sweep_orphans = cfg.sweep_orphans;
    req.isolate_cgroup = parsed.isolate_cgroup;
    req.plugin_requested = parsed.plugin || cfg.plugin.is_some();
    req.plugin_path = parsed
        .plugin_path
        .clone()
        .or_else(|| cfg.plugin.clone())
        .filter(|p| !p.is_empty() && p != "-")
        .map(PathBuf::from);
    req.grace = cfg.grace;
    // RankHint sidecar: CLI flag already merged into cfg by
    // config precedence (CLI > user-global file); repo config
    // keys are rejected at load (T1b). MCP never sets this.
    req.sidecar = cfg.sidecar.clone();
    req.redact_patterns = cfg.redact_extra_patterns.clone();
    req.base_ref = parsed.base.clone();
    req.affected = parsed.affected && command == "run";
    req.select_coverage = parsed.select.is_some() && command == "run";
    req.strategy_failed_first = parsed.strategy.is_some() && command == "run";
    req.select_cfg = crate::select::SelectCfg {
        always_full_globs: cfg.always_full_globs.clone(),
        max_changed_ratio: cfg.max_changed_ratio,
    };
    req.extra_env = cfg.redact_env_allowlist.clone();
    req.extra_warnings = extra_warnings;
    // Runner-arg filters are judged on the merged args for scope:
    // recompute Filtered when config args filtered (Full stays
    // truthful only when nothing filtered).
    if matches!(req.scope, Scope::Full { .. })
        && parsed.suite.is_none()
        && command != "wrap"
        && user_filtered(req.adapter.framework(), &req.user_args)
        && !(parsed.affected || parsed.strategy.is_some() || parsed.select.is_some())
    {
        req.scope = Scope::Filtered;
    }
    Ok(req)
}

fn dispatch_run_family(
    parsed: &Parsed,
    root: PathBuf,
    cfg: &Config,
    secrets: &[String],
) -> Result<i32, ServiceError> {
    let req = build_run_request(parsed, root.clone(), cfg)?;
    if parsed.explain {
        if parsed.json {
            let explained = explain_plan(&req)?;
            let patterns: Vec<&str> = cfg
                .redact_extra_patterns
                .iter()
                .map(String::as_str)
                .collect();
            let argv_redacted: Vec<String> = explained
                .argv
                .iter()
                .map(|a| {
                    fasttest_core::sanitize(&fasttest_core::redact_text(a, secrets, &patterns))
                })
                .collect();
            let mut env = serde_json::json!({
                "schema_version": fasttest_core::SCHEMA_VERSION,
                "command": parsed.command,
                "run_id": null,
                "status": {"phase": "done", "scope": {"kind": req.scope_kind()}, "verified": false, "exit_code": 0},
                "data": {
                    "explains": true,
                    "framework": explained.framework,
                    "detection": match explained.detection_kind { DetectionKind::Exact => "exact", DetectionKind::Wrapper => "wrapper" },
                    "tier": explained.tier,
                    "scope_kind": explained.scope_kind,
                    "timeout_s": explained.timeout_s,
                    "idle_timeout_s": explained.idle_timeout_s,
                    "max_raw_bytes": explained.max_raw_bytes,
                    "summary_max_bytes": cfg.summary_max_bytes,
                    "argv": argv_redacted,
                    "rank_hint": cfg.sidecar.as_ref().map(|p| p.display().to_string()),
                    "selector_args": explained.selector_args,
                    "selection_scope": explained.selection_scope,
                    "env": explained
                        .env
                        .iter()
                        .map(|(k, v)| {
                            (
                                k.clone(),
                                fasttest_core::sanitize(&fasttest_core::redact_text(
                                    v, secrets, &patterns,
                                )),
                            )
                        })
                        .collect::<Vec<_>>(),
                    "artifacts": explained.artifacts,
                },
                "warnings": [],
                "next": [],
            });
            if parsed.strategy.is_some() {
                // --explain shows the final (full) phase argv; the
                // composite runs rerun -> affected -> full (P6).
                env["data"]["strategy"] = serde_json::json!({
                    "phases": ["rerun", "affected", "full"],
                    "final_scope": "full",
                });
            }
            print_stdout(&env.to_string());
        } else if !parsed.quiet {
            print_stdout(explain(&req)?.trim_end());
        }
        return Ok(0);
    }
    let outcome = crate::service::run(&req)?;
    Ok(emit_outcome(
        &parsed.command,
        parsed,
        &outcome,
        &root,
        cfg,
        secrets,
    ))
}

fn dispatch_rerun(
    parsed: &Parsed,
    root: PathBuf,
    cfg: &Config,
    secrets: &[String],
) -> Result<i32, ServiceError> {
    let reference = parsed
        .positionals
        .first()
        .cloned()
        .unwrap_or_else(|| "last".to_owned());
    let req = RerunRequest {
        root,
        state_dir: parsed.state_dir.clone(),
        reference,
        timeout: cfg.timeout,
        max_raw_bytes: cfg.max_raw_bytes,
        grace: cfg.grace,
        allow_unverified: parsed.allow_unverified,
        flaky_pass: cfg.flaky_pass,
        idle_timeout: None,
        sweep_orphans: cfg.sweep_orphans,
        // Rerun is a write path: the same redaction inputs as `run`
        // (config `[redact]` incl. `FASTTEST_REDACT_*`), so the new
        // run redacts what it stores and keeps the allowlist
        // semantics (Persistence invariants, ADR-027).
        redact_patterns: cfg.redact_extra_patterns.clone(),
        extra_env: cfg.redact_env_allowlist.clone(),
        predetermined_run_id: None,
    };
    let outcome = read::rerun(&req)?;
    let root_for_render = req.root.clone();
    Ok(emit_outcome(
        "rerun",
        parsed,
        &outcome,
        &root_for_render,
        cfg,
        secrets,
    ))
}

fn dispatch_read(
    parsed: &Parsed,
    root: PathBuf,
    cfg: &Config,
    secrets: &[String],
) -> Result<i32, ServiceError> {
    let state = parsed.state_dir.clone();
    let command = parsed.command.as_str();
    let result = match command {
        "failures" => read::failures(
            &root,
            state,
            parsed.positionals.first().map(String::as_str),
            parsed.page.unwrap_or(1),
            cfg,
            secrets,
        )?,
        "detail" => read::detail(
            &root,
            state,
            parsed.positionals.first().map_or("", String::as_str),
            parsed.offset.unwrap_or(0),
            parsed.limit.unwrap_or(50),
            cfg,
            secrets,
        )?,
        "raw" => read::raw(
            &root,
            state,
            parsed.positionals.first().map_or("", String::as_str),
            parsed.stream.as_deref().unwrap_or(""),
            parsed.offset.unwrap_or(0),
            parsed.len,
            parsed.unredacted,
            cfg,
            secrets,
        )?,
        "status" => read::status(
            &root,
            state,
            parsed.runner.as_deref(),
            parsed.suite.as_deref(),
            cfg,
        )?,
        "history" => read::history(
            &root,
            state,
            parsed.test.as_deref(),
            parsed.group.as_deref(),
            parsed.limit.unwrap_or(50),
            cfg,
            secrets,
        )?,
        "flaky" => read::flaky(&root, state, cfg, secrets)?,
        "plan" => read::plan(
            &root,
            state,
            parsed.runner.as_deref(),
            parsed.base.as_deref(),
            parsed.select.is_some(),
            cfg,
        )?,
        "trust" => read::trust(&root, state, parsed.revoke)?,
        "cancel" => read::cancel(
            &root,
            state,
            parsed.positionals.first().map_or("", String::as_str),
        )?,
        "gc" => read::gc(&root, state, cfg)?,
        "reindex" => read::reindex(&root, state)?,
        "doctor" => read::doctor(&root, state)?,
        "export" => read::export_jsonl(
            &root,
            state,
            parsed.positionals.first().map(String::as_str),
            cfg,
            secrets,
        )?,
        other => {
            return Err(ServiceError::usage(
                "usage",
                format!("unknown command {other:?}"),
                "run `fasttest --help` for the command list",
            ));
        }
    };
    let exit = i32::from(result.exit_code);
    if command == "export"
        && let Some(out) = &parsed.out
    {
        // `--out <file>`: JSONL goes to the file (0600), not stdout.
        let bytes = result.payload_bytes.clone().unwrap_or_default();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(out)
                .map_err(|e| {
                    ServiceError::coded("io", 3, format!("export --out {}: {e}", out.display()), "")
                })?;
            use std::io::Write as _;
            f.write_all(&bytes).map_err(|e| {
                ServiceError::coded("io", 3, format!("export --out {}: {e}", out.display()), "")
            })?;
        }
        #[cfg(not(unix))]
        {
            std::fs::write(out, &bytes).map_err(|e| {
                ServiceError::coded("io", 3, format!("export --out {}: {e}", out.display()), "")
            })?;
        }
        let mut result = result;
        result.payload_bytes = None;
        print_read_result(command, parsed, &result);
        return Ok(exit);
    }
    print_read_result(command, parsed, &result);
    Ok(exit)
}

/// CLI entry point. Returns the process exit code.
pub fn main_entry(args: Vec<OsString>) -> i32 {
    // `__supervise <spec.json>`: detached-supervisor re-exec entry
    // (ADR-004, spawned by the MCP server; never a user command).
    if args.get(1).is_some_and(|a| a == "__supervise") {
        let Some(spec) = args.get(2) else {
            eprintln!("__supervise needs a spec path");
            return 2;
        };
        return crate::service::detached::supervise_main(Path::new(spec));
    }
    let parsed = match parse::parse(&args) {
        Ok(ParseOutcome::Help(topic)) => {
            print_stdout(help::full_help(topic.as_deref()).trim_end());
            return 0;
        }
        Ok(ParseOutcome::Cmd(p)) => p,
        Err(e) => {
            // Best-effort --json detection for the error envelope.
            let json = args.iter().any(|a| a.to_string_lossy().contains("--json"));
            let err = ServiceError::usage("usage", e.message.clone(), e.hint.clone());
            return print_error(&e.command, json, false, &err);
        }
    };
    let command = parsed.command.clone();
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    if command == "mcp" {
        let root = match config::discover_root(&cwd, parsed.root.as_deref()) {
            Ok(root) => root,
            Err(e) => {
                eprintln!("error[root_not_found]: {}", e.message);
                return 2;
            }
        };
        let canonical = std::fs::canonicalize(&root).unwrap_or(root);
        return crate::mcp::serve(&canonical, parsed.state_dir.clone());
    }
    let root = match config::discover_root(&cwd, parsed.root.as_deref()) {
        Ok(root) => root,
        Err(e) => {
            let err = ServiceError::usage(
                "root_not_found",
                e.message.clone(),
                "pass --root <dir> or run from the repository",
            );
            return print_error(&command, parsed.json, parsed.quiet, &err);
        }
    };
    let cli_overrides = CliOverrides {
        timeout: parsed.timeout,
        summary_max_bytes: parsed.summary_max_bytes,
        max_raw_bytes: parsed.max_raw_bytes,
        flaky_pass: parsed.flaky_pass,
        sweep_orphans: parsed.sweep_orphans,
        sidecar: parsed.rank_hint.clone(),
    };
    let env: Vec<(String, String)> = std::env::vars().collect();
    let cfg = match config::load(&root, &cli_overrides, &env) {
        Ok(cfg) => cfg,
        Err(e) => {
            let err = ServiceError::usage(
                e.code,
                e.message.clone(),
                "fix fasttest.toml or the FASTTEST_* env",
            );
            return print_error(&command, parsed.json, parsed.quiet, &err);
        }
    };
    let secrets = crate::service::collect_secrets(&cfg);
    let canonical_root = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
    let outcome = match command.as_str() {
        "run" | "verify" | "wrap" => {
            dispatch_run_family(&parsed, canonical_root.clone(), &cfg, &secrets)
        }
        "rerun" => dispatch_rerun(&parsed, canonical_root.clone(), &cfg, &secrets),
        _ => dispatch_read(&parsed, canonical_root.clone(), &cfg, &secrets),
    };
    match outcome {
        Ok(code) => code,
        Err(e) => print_error(&command, parsed.json, parsed.quiet, &e),
    }
}
