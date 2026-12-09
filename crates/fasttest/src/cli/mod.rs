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
    ReadResult, RerunRequest, RunOutcome, RunRequest, ServiceError, explain, explain_plan, read,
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

fn warning_objects(warnings: &[String]) -> Vec<serde_json::Value> {
    warnings
        .iter()
        .map(|w| serde_json::json!({"code": w}))
        .collect()
}

/// Print a CONTRACTS §2 error envelope (JSON) or text line; returns exit.
fn print_error(command: &str, json: bool, quiet: bool, err: &ServiceError) -> i32 {
    let (code, exit) = err.code_and_exit();
    if json {
        let env = serde_json::json!({
            "schema_version": fasttest_core::SCHEMA_VERSION,
            "command": command,
            "run_id": null,
            "status": null,
            "next": [],
            "error": {"code": code, "message": err.message(), "hint": err.hint()},
        });
        print_stdout(&env.to_string());
    } else if !quiet {
        print_stderr(&format!("error[{}]: {}", code, err.message()));
        if !err.hint().is_empty() {
            print_stderr(&format!("hint: {}", err.hint()));
        }
    }
    i32::from(exit)
}

fn print_read_result(command: &str, parsed: &Parsed, result: &ReadResult) {
    if parsed.json {
        let env = serde_json::json!({
            "schema_version": fasttest_core::SCHEMA_VERSION,
            "command": command,
            "run_id": result.run_id.as_ref().map(|id| id.as_str()),
            "status": read::envelope_status(result),
            "data": result.data,
            "warnings": warning_objects(&result.warnings),
            "next": result.next,
        });
        print_stdout(&env.to_string());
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
    print_stdout(&render_read_text(command, result));
}

fn render_read_text(command: &str, result: &ReadResult) -> String {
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

fn print_run_text(command: &str, outcome: &RunOutcome, parsed: &Parsed) {
    if parsed.quiet && !parsed.json {
        return;
    }
    let verdict = outcome.status.verdict();
    print_stdout(&format!("argv: {}", outcome.argv.join(" ")));
    print_stdout(&format!(
        "{} {} (run {}, exit {})",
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
            .map(|s| fasttest_core::sanitize(&format!("{}:{}", s.file, s.line)))
            .unwrap_or_default();
        print_stdout(&format!(
            "  {:?} {:?} x{} {} {}",
            rep.origin,
            rep.kind,
            g.group.count,
            site,
            g.group.fp_strict.as_str()
        ));
        print_stdout(&format!(
            "    {}",
            fasttest_core::sanitize(rep.message.lines().next().unwrap_or_default())
        ));
    }
    for w in &outcome.warnings {
        print_stdout(&format!("warning: {w}"));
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
    if parsed.json {
        let patterns: Vec<&str> = cfg
            .redact_extra_patterns
            .iter()
            .map(String::as_str)
            .collect();
        print_stdout(&render_json(
            outcome,
            root,
            cfg.summary_max_bytes,
            command,
            secrets,
            &patterns,
        ));
    } else {
        print_run_text(command, outcome, parsed);
    }
    code
}

fn framework_of_runner(name: &str) -> Option<Framework> {
    match name {
        "cargo" => Some(Framework::Cargo),
        "nextest" => Some(Framework::Nextest),
        "igl" => Some(Framework::Igl),
        "pytest" => Some(Framework::Pytest),
        "vitest" => Some(Framework::Vitest),
        "tsc" => Some(Framework::Tsc),
        _ => None,
    }
}

/// Build the detection + effective user args for a runner from CLI
/// trailing args. Accepts both the bare form (`-- -k x`) and the
/// full invocation (`-- cargo test -k x`): launcher tokens are
/// consumed as in the original slice.
fn build_detection(framework: Framework, user_args: &[OsString]) -> (Detection, Vec<OsString>) {
    let mut rest = user_args.to_vec();
    let mut prefix: Vec<OsString> = Vec::new();
    let head = rest
        .first()
        .map(|a| {
            a.to_string_lossy()
                .rsplit('/')
                .next()
                .unwrap_or("")
                .to_owned()
        })
        .unwrap_or_default();
    let second = rest
        .get(1)
        .map(|a| a.to_string_lossy().into_owned())
        .unwrap_or_default();
    let third = rest
        .get(2)
        .map(|a| a.to_string_lossy().into_owned())
        .unwrap_or_default();
    match framework {
        Framework::Pytest => {
            if head == "pytest" || head == "py.test" {
                prefix.push(rest.remove(0));
            } else if ((head == "python" || head == "python3")
                && second == "-m"
                && third == "pytest")
                || (head == "uv" && second == "run" && third == "pytest")
            {
                prefix.extend(rest.drain(..3));
            }
            if prefix.is_empty() {
                prefix.push(OsString::from("pytest"));
            }
        }
        Framework::Vitest => {
            if head == "vitest" {
                prefix.push(rest.remove(0));
                if rest.first().is_some_and(|a| a.to_string_lossy() == "run") {
                    rest.remove(0);
                }
            } else {
                prefix.push(OsString::from("vitest"));
            }
        }
        Framework::Tsc => {
            if head == "tsc" || head == "tsc.cmd" {
                prefix.push(rest.remove(0));
            } else {
                prefix.push(OsString::from("tsc"));
            }
        }
        Framework::Nextest => {
            if head == "cargo" {
                prefix.push(rest.remove(0));
                if rest
                    .first()
                    .is_some_and(|a| a.to_string_lossy() == "nextest")
                {
                    prefix.push(rest.remove(0));
                }
            } else if head == "nextest" || head == "cargo-nextest" {
                prefix.push(rest.remove(0));
            }
            if rest.first().is_some_and(|a| a.to_string_lossy() == "run") {
                rest.remove(0);
            }
            if prefix.is_empty() {
                prefix = vec![OsString::from("cargo"), OsString::from("nextest")];
            }
        }
        Framework::Cargo | Framework::Igl => {
            if head == "cargo" || head == "igl" {
                prefix.push(rest.remove(0));
            }
            if prefix.is_empty() {
                prefix.push(OsString::from(match framework {
                    Framework::Cargo => "cargo",
                    _ => "igl",
                }));
            }
        }
        _ => {}
    }
    let (subcommand, invocation) = match framework {
        Framework::Nextest => ("run".to_owned(), InvocationKind::Test),
        Framework::Cargo | Framework::Igl => {
            let first = rest
                .first()
                .map(|a| a.to_string_lossy().into_owned())
                .unwrap_or_else(|| "test".to_owned());
            let (sub, inv) = match first.as_str() {
                "build" => ("build", InvocationKind::Build),
                "check" => ("check", InvocationKind::Build),
                "clippy" => ("clippy", InvocationKind::Lint),
                _ => ("test", InvocationKind::Test),
            };
            if !rest.is_empty() && ["test", "build", "check", "clippy"].contains(&first.as_str()) {
                rest.remove(0);
            }
            (sub.to_owned(), inv)
        }
        Framework::Tsc => (String::new(), InvocationKind::Build),
        _ => (String::new(), InvocationKind::Test),
    };
    (
        Detection {
            kind: DetectionKind::Exact,
            framework,
            invocation,
            subcommand,
            args_from: prefix.len(),
            prefix,
        },
        rest,
    )
}

const FLAG_VALUE_SKIP: &[&str] = &[
    "-k",
    "-m",
    "-o",
    "-p",
    "-c",
    "--deselect",
    "--rootdir",
    "--junitxml",
    "--cov",
    "--test",
    "--bench",
    "--example",
    "-t",
    "-E",
    "--filter-expr",
    "--profile",
    "--tool-config-file",
    "-p",
    "--package",
    "--target",
    "--features",
    "--config",
    "--outputFile",
    "--reporter",
];

/// Whether the user explicitly filtered the run (positionals /
/// selection flags). A filtered pass is never verified (exit 7).
fn user_filtered(framework: Framework, args: &[OsString]) -> bool {
    let mut i = 0usize;
    while i < args.len() {
        let token = args[i].to_string_lossy().into_owned();
        if token == "--" {
            // Everything after -- is a filter in every Tier-1 runner.
            return i + 1 < args.len();
        }
        if token.starts_with('-') {
            // Attached -k<expr> / -t<pattern> forms.
            if (token.starts_with("-k") && token.len() > 2)
                || (token.starts_with("-t") && token.len() > 2)
            {
                return true;
            }
            let name = token.split('=').next().unwrap_or(&token).to_owned();
            if matches!(
                name.as_str(),
                "-k" | "--keyword"
                    | "-t"
                    | "--testNamePattern"
                    | "-E"
                    | "--filter-expr"
                    | "--lf"
                    | "--failed-first"
                    | "--test"
                    | "--bench"
                    | "--example"
            ) {
                return true;
            }
            if FLAG_VALUE_SKIP.contains(&name.as_str()) && !token.contains('=') {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        // Positional selection.
        return matches!(
            framework,
            Framework::Pytest
                | Framework::Cargo
                | Framework::Nextest
                | Framework::Vitest
                | Framework::Igl
        );
    }
    false
}

fn detect_framework_from_root(root: &Path, cfg: &Config) -> Result<Framework, ServiceError> {
    if let Some(name) = &cfg.default_runner {
        return framework_of_runner(name).ok_or_else(|| {
            ServiceError::usage(
                "runner_not_detected",
                format!("config default_runner {name:?} is not a Tier-1 runner"),
                "set [project] default_runner to cargo|nextest|igl|pytest|vitest|tsc, or pass --runner",
            )
        });
    }
    if root.join("Cargo.toml").exists() {
        return Ok(Framework::Cargo);
    }
    if root.join("pyproject.toml").exists() || root.join("setup.py").exists() {
        return Ok(Framework::Pytest);
    }
    let pkg = root.join("package.json");
    if pkg.is_file() {
        let text = std::fs::read_to_string(&pkg).unwrap_or_default();
        let has_vitest = text.contains("\"vitest\"");
        let has_tsc = text.contains("\"typescript\"");
        return match (has_vitest, has_tsc) {
            (true, false) => Ok(Framework::Vitest),
            (false, true) => Ok(Framework::Tsc),
            (true, true) => Err(ServiceError::usage(
                "runner_ambiguous",
                "package.json declares both vitest and typescript",
                "pass --runner vitest|tsc",
            )),
            _ => Err(ServiceError::usage(
                "runner_not_detected",
                "package.json declares neither vitest nor typescript",
                "pass --runner <fw> or set [project] default_runner",
            )),
        };
    }
    Err(ServiceError::usage(
        "runner_not_detected",
        "no runner detected at this root",
        "pass --runner cargo|nextest|igl|pytest|vitest|tsc, or set [project] default_runner",
    ))
}

/// Assemble the RunRequest for run/verify/wrap.
fn build_run_request(
    parsed: &Parsed,
    root: PathBuf,
    cfg: &Config,
) -> Result<RunRequest, ServiceError> {
    let command = parsed.command.as_str();
    let is_verify = command == "verify";
    let mut extra_warnings: Vec<String> = Vec::new();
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
                "suites must invoke a Tier-1 runner",
            ));
        };
        let args: Vec<OsString> = argv_os
            .iter()
            .skip(detection.args_from.min(argv_os.len()))
            .cloned()
            .collect();
        let is_generic = detection.framework == Framework::Generic;
        let scope = if is_generic { Scope::Wrap } else { Scope::Full };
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
                        format!("runner {name:?} is not a Tier-1 runner (cargo|nextest|igl|pytest|vitest|tsc)"),
                        "Tier-2 runners land in P4; pass a Tier-1 --runner",
                    )
                })?
            }
            None => detect_framework_from_root(&root, cfg)?,
        };
        let Some(adapter) = by_framework(framework) else {
            return Err(ServiceError::usage(
                "runner_not_detected",
                format!("runner {framework:?} is not registered"),
                "pass --runner cargo|nextest|igl|pytest|vitest|tsc",
            ));
        };
        let (detection, args) = build_detection(framework, &parsed.runner_args);
        let scope = if parsed.affected || parsed.strategy.is_some() {
            // Selection lands in P3; P1 runs the full suite and says so.
            extra_warnings.push("selection_full_fallback".to_owned());
            Scope::Full
        } else if user_filtered(framework, &args) {
            Scope::Filtered
        } else {
            Scope::Full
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
    req.no_doctests = parsed.no_doctests;
    req.idle_timeout = parsed.idle_timeout;
    req.sweep_orphans = cfg.sweep_orphans;
    req.isolate_cgroup = parsed.isolate_cgroup;
    req.plugin_requested = parsed.plugin;
    req.grace = cfg.grace;
    req.base_ref = parsed.base.clone();
    req.extra_warnings = extra_warnings;
    // Runner-arg filters are judged on the merged args for scope:
    // recompute Filtered when config args filtered (Full stays
    // truthful only when nothing filtered).
    if req.scope == Scope::Full
        && parsed.suite.is_none()
        && command != "wrap"
        && user_filtered(req.adapter.framework(), &req.user_args)
        && !(parsed.affected || parsed.strategy.is_some())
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
            let env = serde_json::json!({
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
                    "env": explained.env,
                    "artifacts": explained.artifacts,
                },
                "warnings": [],
                "next": [],
            });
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
        )?,
        "trust" => read::trust(&root, state, parsed.revoke)?,
        "cancel" => read::cancel(
            &root,
            state,
            parsed.positionals.first().map_or("", String::as_str),
        )?,
        "gc" => read::gc(&root, state)?,
        "reindex" => read::reindex(&root, state)?,
        "doctor" => read::doctor(&root, state)?,
        other => {
            return Err(ServiceError::usage(
                "usage",
                format!("unknown command {other:?}"),
                "run `fasttest --help` for the command list",
            ));
        }
    };
    let exit = i32::from(result.exit_code);
    print_read_result(command, parsed, &result);
    Ok(exit)
}

/// CLI entry point. Returns the process exit code.
pub fn main_entry(args: Vec<OsString>) -> i32 {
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
    // `mcp`: protocol lands in P2; consume stdin to EOF so embedded
    // clients see a clean exit instead of a usage error.
    if command == "mcp" {
        use std::io::Read as _;
        let mut sink = Vec::new();
        let _ = std::io::stdin().lock().read_to_end(&mut sink);
        return 0;
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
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
    };
    let env: Vec<(String, String)> = std::env::vars().collect();
    let cfg = match config::load(&root, &cli_overrides, &env) {
        Ok(cfg) => cfg,
        Err(e) => {
            let err = ServiceError::usage(
                "config_invalid",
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
