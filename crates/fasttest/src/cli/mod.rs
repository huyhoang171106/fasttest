//! CLI front end (calls only `service`, ARCHITECTURE §1 — the
//! verify.sh boundary gate enforces it).
//!
//! This slice implements `run` / `verify` for the Tier-1 Rust
//! runners (`--runner cargo|nextest|igl`) end-to-end. The full
//! CONTRACTS §1 surface lands with the CLI feature.

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use fasttest_core::{Framework, InvocationKind};

use crate::adapters::{Detection, DetectionKind};
use crate::service::{RunRequest, render::render_json};

const USAGE: &str = "usage: fasttest <run|verify> --json --runner <cargo|nextest|igl> [--root <dir>] [--state-dir <dir>] [--timeout <90s|5m|1h>] [--allow-unverified] [--summary-max-bytes <n>] [-- <runner args...>]";

fn eprint_line(s: &str) {
    let mut err = std::io::stderr().lock();
    let _ = writeln!(err, "{s}");
}

fn out_line(s: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{s}");
}

/// Parse a CONTRACTS duration (`90s`, `5m`, `1h`, or bare seconds).
pub fn parse_duration(s: &str) -> Option<Duration> {
    let t = s.trim();
    let (num, mult) = if let Some(n) = t.strip_suffix('s') {
        (n, 1u64)
    } else if let Some(n) = t.strip_suffix('m') {
        (n, 60)
    } else if let Some(n) = t.strip_suffix('h') {
        (n, 3600)
    } else {
        (t, 1)
    };
    let secs: u64 = num.trim().parse().ok()?;
    Some(Duration::from_secs(secs.checked_mul(mult)?))
}

struct Parsed {
    command: String,
    json: bool,
    runner: Framework,
    root: PathBuf,
    state_dir: Option<PathBuf>,
    timeout: Duration,
    allow_unverified: bool,
    summary_max: usize,
    max_raw: u64,
    user_args: Vec<OsString>,
}

fn parse_args(args: &[OsString]) -> Result<Parsed, String> {
    if args.len() < 2 {
        return Err(USAGE.to_owned());
    }
    let command = args[1].to_string_lossy().into_owned();
    if command != "run" && command != "verify" {
        return Err(format!("unknown command {command:?}\n{USAGE}"));
    }
    let mut json = false;
    let mut runner: Option<Framework> = None;
    let mut root = std::env::current_dir().map_err(|e| e.to_string())?;
    let mut state_dir: Option<PathBuf> = None;
    let mut timeout = Duration::from_secs(30 * 60);
    let mut allow_unverified = false;
    let mut summary_max = 4096usize;
    let mut max_raw = 64 * 1024 * 1024u64;
    let mut user_args: Vec<OsString> = Vec::new();

    let mut i = 2usize;
    while i < args.len() {
        let a = args[i].to_string_lossy().into_owned();
        match a.as_str() {
            "--" => {
                user_args.extend(args[i + 1..].iter().cloned());
                break;
            }
            "--json" => json = true,
            "--allow-unverified" => allow_unverified = true,
            "--quiet" => {}
            "--runner"
            | "--root"
            | "--state-dir"
            | "--timeout"
            | "--summary-max-bytes"
            | "--max-raw-bytes" => {
                let v = args
                    .get(i + 1)
                    .ok_or_else(|| format!("{a} needs a value"))?
                    .to_string_lossy()
                    .into_owned();
                i += 1;
                match a.as_str() {
                    "--runner" => {
                        runner = Some(match v.as_str() {
                            "cargo" => Framework::Cargo,
                            "nextest" => Framework::Nextest,
                            "igl" => Framework::Igl,
                            other => {
                                return Err(format!(
                                    "unsupported runner {other:?} (this slice: cargo|nextest|igl)"
                                ));
                            }
                        });
                    }
                    "--root" => root = PathBuf::from(v),
                    "--state-dir" => state_dir = Some(PathBuf::from(v)),
                    "--timeout" => {
                        timeout =
                            parse_duration(&v).ok_or_else(|| format!("bad duration {v:?}"))?;
                    }
                    "--summary-max-bytes" => {
                        summary_max = v.parse().map_err(|_| "bad summary-max-bytes".to_owned())?;
                    }
                    "--max-raw-bytes" => {
                        max_raw = v.parse().map_err(|_| "bad max-raw-bytes".to_owned())?;
                    }
                    _ => unreachable!(),
                }
            }
            other => {
                if let Some(v) = other.strip_prefix("--runner=") {
                    runner = Some(match v {
                        "cargo" => Framework::Cargo,
                        "nextest" => Framework::Nextest,
                        "igl" => Framework::Igl,
                        x => return Err(format!("unsupported runner {x:?}")),
                    });
                } else if let Some(v) = other.strip_prefix("--timeout=") {
                    timeout = parse_duration(v).ok_or_else(|| format!("bad duration {v:?}"))?;
                } else if let Some(v) = other.strip_prefix("--root=") {
                    root = PathBuf::from(v);
                } else if let Some(v) = other.strip_prefix("--state-dir=") {
                    state_dir = Some(PathBuf::from(v));
                } else {
                    return Err(format!("unknown flag {other:?}\n{USAGE}"));
                }
            }
        }
        i += 1;
    }
    let runner = runner.ok_or_else(|| format!("--runner is required in this slice\n{USAGE}"))?;
    Ok(Parsed {
        command,
        json,
        runner,
        root,
        state_dir,
        timeout,
        allow_unverified,
        summary_max,
        max_raw,
        user_args,
    })
}

/// Build the detection + effective user args for a runner.
/// Accepts both `-- <args-after-subcommand>` and the full command
/// after `--` (`-- cargo test …`): leading program/subcommand
/// tokens are consumed. For cargo/igl a leading
/// `test|build|check|clippy` token is the subcommand; nextest
/// consumes an optional `run`.
fn build_detection(p: &Parsed) -> (Detection, Vec<OsString>) {
    let mut rest = p.user_args.clone();
    // Strip leading program tokens (`cargo`, `cargo nextest`, `igl`…).
    for _ in 0..2 {
        let first = rest
            .first()
            .map(|a| {
                let s = a.to_string_lossy();
                s.rsplit('/').next().unwrap_or(&s).to_owned()
            })
            .unwrap_or_default();
        match first.as_str() {
            "cargo" | "igl" | "nextest" | "cargo-nextest" => {
                rest.remove(0);
                let second = rest
                    .first()
                    .map(|a| a.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if first == "cargo" && second == "nextest" {
                    rest.remove(0);
                }
            }
            _ => break,
        }
    }
    let (subcommand, invocation, args_from) = match p.runner {
        Framework::Nextest => {
            if rest.first().is_some_and(|a| a.to_string_lossy() == "run") {
                rest.remove(0);
            }
            ("run".to_owned(), InvocationKind::Test, 3usize)
        }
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
            if ["test", "build", "check", "clippy"].contains(&first.as_str()) {
                rest.remove(0);
            }
            (sub.to_owned(), inv, 2usize)
        }
        _ => ("test".to_owned(), InvocationKind::Test, 2usize),
    };
    (
        Detection {
            kind: DetectionKind::Exact,
            framework: p.runner,
            invocation,
            subcommand,
            args_from,
        },
        rest,
    )
}

/// CLI entry point. Returns the process exit code.
pub fn main_entry(args: Vec<OsString>) -> i32 {
    let parsed = match parse_args(&args) {
        Ok(p) => p,
        Err(e) => {
            eprint_line(&e);
            return 2;
        }
    };
    let Some(adapter) = crate::adapters::by_framework(parsed.runner) else {
        eprint_line("runner not registered");
        return 2;
    };
    let (detection, user_args) = build_detection(&parsed);
    let verify = parsed.command == "verify";
    let req = RunRequest {
        root: parsed.root.clone(),
        state_dir: parsed.state_dir.clone(),
        adapter,
        detection,
        user_args,
        timeout: parsed.timeout,
        max_raw_bytes: parsed.max_raw,
        verify,
        allow_unverified: parsed.allow_unverified,
    };
    match crate::service::run(&req) {
        Ok(outcome) => {
            let code = outcome.status.exit_code() as i32;
            if parsed.json {
                out_line(&render_json(
                    &outcome,
                    &parsed.root,
                    parsed.summary_max,
                    &parsed.command,
                ));
            } else {
                let verdict = outcome.status.verdict();
                out_line(&format!("argv: {}", outcome.argv.join(" ")));
                out_line(&format!(
                    "{} {} (run {}, exit {})",
                    parsed.command,
                    serde_json::to_string(&verdict).unwrap_or_default(),
                    outcome.run_id.as_str(),
                    code,
                ));
                for g in &outcome.groups {
                    let rep = &g.group.representative;
                    let site = rep
                        .site
                        .as_ref()
                        .map(|s| format!("{}:{}", s.file, s.line))
                        .unwrap_or_default();
                    out_line(&format!(
                        "  {:?} {:?} x{} {} {}",
                        rep.origin,
                        rep.kind,
                        g.group.count,
                        site,
                        g.group.fp_strict.as_str()
                    ));
                    out_line(&format!(
                        "    {}",
                        rep.message.lines().next().unwrap_or_default()
                    ));
                }
            }
            code
        }
        Err(e) => {
            eprint_line(&format!("error: {e}"));
            3
        }
    }
}
