//! CLI front end (calls only `service`, ARCHITECTURE §1 — the
//! verify.sh boundary gate enforces it).
//!
//! This slice implements `run` / `verify` for the Tier-1
//! runners (`--runner cargo|nextest|igl|pytest|vitest|tsc`)
//! end-to-end plus `wrap` for ad-hoc commands (always
//! unverified, VAL-ADAPT1-007) and `--explain` plan printing.
//! The full CONTRACTS §1 surface lands with the CLI feature.

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use fasttest_core::{Framework, InvocationKind};

use crate::adapters::{Detection, DetectionKind};
use crate::service::{RunRequest, render::render_json};

const USAGE: &str = "usage: fasttest <run|verify> --json --runner <cargo|nextest|igl|pytest|vitest|tsc> [--explain] [--root <dir>] [--state-dir <dir>] [--timeout <90s|5m|1h>] [--allow-unverified] [--summary-max-bytes <n>] [-- <runner args...>]\n       fasttest wrap --json [--root <dir>] [-- <argv...>]";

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
    explain: bool,
    summary_max: usize,
    max_raw: u64,
    user_args: Vec<OsString>,
}

fn parse_args(args: &[OsString]) -> Result<Parsed, String> {
    if args.len() < 2 {
        return Err(USAGE.to_owned());
    }
    let command = args[1].to_string_lossy().into_owned();
    if command != "run" && command != "verify" && command != "wrap" {
        return Err(format!("unknown command {command:?}\n{USAGE}"));
    }
    let is_wrap = command == "wrap";
    let mut json = false;
    let mut runner: Option<Framework> = None;
    let mut root = std::env::current_dir().map_err(|e| e.to_string())?;
    let mut state_dir: Option<PathBuf> = None;
    let mut timeout = Duration::from_secs(30 * 60);
    let mut allow_unverified = false;
    let mut explain = false;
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
            "--explain" => explain = true,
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
                            "pytest" => Framework::Pytest,
                            "vitest" => Framework::Vitest,
                            "tsc" => Framework::Tsc,
                            "generic" => {
                                return Err("generic is CLI-only via `fasttest wrap`".to_owned());
                            }
                            other => {
                                return Err(format!(
                                    "unsupported runner {other:?} (this slice: cargo|nextest|igl|pytest|vitest|tsc)"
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
                        "pytest" => Framework::Pytest,
                        "vitest" => Framework::Vitest,
                        "tsc" => Framework::Tsc,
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
    let runner = if is_wrap {
        Framework::Generic
    } else {
        runner.ok_or_else(|| format!("--runner is required in this slice\n{USAGE}"))?
    };
    if is_wrap && user_args.is_empty() {
        return Err(format!("wrap needs a command after --\n{USAGE}"));
    }
    Ok(Parsed {
        command,
        json,
        runner,
        explain,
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
    // wrap: the whole argv is the command; plan passes it through.
    if p.runner == Framework::Generic {
        return (
            Detection {
                kind: DetectionKind::Exact,
                framework: Framework::Generic,
                invocation: InvocationKind::Build,
                subcommand: "wrap".to_owned(),
                args_from: 1,
                prefix: p
                    .user_args
                    .first()
                    .map(|a| vec![a.clone()])
                    .unwrap_or_default(),
            },
            p.user_args.clone(),
        );
    }
    let mut rest = p.user_args.clone();
    let mut prefix: Vec<OsString> = Vec::new();
    // Consume a leading launcher the user repeated (`cargo test`,
    // `python3 -m pytest`, `vitest run`, `tsc`…).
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
    match p.runner {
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
                prefix.push(OsString::from(match p.runner {
                    Framework::Cargo => "cargo",
                    _ => "igl",
                }));
            }
        }
        _ => {}
    }
    let (subcommand, invocation) = match p.runner {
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
            if ["test", "build", "check", "clippy"].contains(&first.as_str()) {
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
            framework: p.runner,
            invocation,
            subcommand,
            args_from: prefix.len(),
            prefix,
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
    if parsed.explain && parsed.command != "wrap" {
        return match crate::service::explain(&req) {
            Ok(text) => {
                out_line(text.trim_end());
                0
            }
            Err(e) => {
                eprint_line(&format!("error: {e}"));
                3
            }
        };
    }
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
