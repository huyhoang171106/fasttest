//! Argument parsing for the CONTRACTS §1 CLI surface. Hand-rolled
//! (the previous slice's parser, extended): `--flag value` and
//! `--flag=value` everywhere, globals before or after the
//! subcommand, everything after `--` passed to the runner.

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use crate::config::{parse_duration, parse_size};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Color {
    Never,
    Auto,
    Always,
}

/// A parse failure (exit 2, `usage`).
#[derive(Debug, Clone)]
pub struct ParseError {
    pub command: String,
    pub message: String,
    pub hint: String,
}

impl ParseError {
    fn new(command: &str, message: impl Into<String>, hint: impl Into<String>) -> Self {
        Self {
            command: command.to_owned(),
            message: message.into(),
            hint: hint.into(),
        }
    }
}

pub enum ParseOutcome {
    Help(Option<String>),
    Cmd(Box<Parsed>),
}

/// Fully parsed command line.
#[derive(Debug, Clone, Default)]
pub struct Parsed {
    pub command: String,
    pub json: bool,
    pub quiet: bool,
    pub color: Option<Color>,
    pub root: Option<PathBuf>,
    pub state_dir: Option<PathBuf>,
    pub runner: Option<String>,
    pub suite: Option<String>,
    pub affected: bool,
    pub base: Option<String>,
    pub strategy: Option<String>,
    /// `--select=<tier>` (only `coverage` defined; P7 deferred
    /// tier, ADR-024). `run`/`plan` only, never the default.
    pub select: Option<String>,
    pub timeout: Option<Duration>,
    pub idle_timeout: Option<Duration>,
    pub summary_max_bytes: Option<usize>,
    pub max_raw_bytes: Option<u64>,
    pub flaky_pass: Option<bool>,
    pub isolate_cgroup: bool,
    pub sweep_orphans: bool,
    pub allow_empty: bool,
    /// `--no-cache` (run only, ADR-034).
    pub no_cache: bool,
    pub allow_unverified: bool,
    pub explain: bool,
    pub plugin: bool,
    pub plugin_path: Option<String>,
    pub no_doctests: bool,
    /// `--rank-hint <path>`: RankHint sidecar (run/verify only).
    pub rank_hint: Option<PathBuf>,
    /// `export --format <fmt>` (only `jsonl` is defined, P9).
    pub format: Option<String>,
    /// `export --out <file>`.
    pub out: Option<PathBuf>,
    pub revoke: bool,
    pub unredacted: bool,
    pub page: Option<usize>,
    pub offset: Option<usize>,
    pub limit: Option<usize>,
    pub stream: Option<String>,
    pub len: Option<usize>,
    pub test: Option<String>,
    pub group: Option<String>,
    pub positionals: Vec<String>,
    pub runner_args: Vec<OsString>,
}

const VALUE_FLAGS: &[&str] = &[
    "--root",
    "--state-dir",
    "--color",
    "--runner",
    "--suite",
    "--base",
    "--strategy",
    "--select",
    "--timeout",
    "--idle-timeout",
    "--summary-max-bytes",
    "--max-raw-bytes",
    "--flaky",
    "--isolate",
    "--page",
    "--offset",
    "--limit",
    "--stream",
    "--len",
    "--test",
    "--group",
    "--rank-hint",
    "--format",
    "--out",
];

/// Runtime flags shared by run/verify (CONTRACTS §1 RUNTIME).
const RUNTIME_VALUE: &[&str] = &[
    "--timeout",
    "--idle-timeout",
    "--summary-max-bytes",
    "--max-raw-bytes",
    "--flaky",
    "--isolate",
];
const RUNTIME_BOOL: &[&str] = &["--sweep-orphans", "--allow-empty"];

fn usage_for(command: &str) -> String {
    format!("fasttest {command} --help")
}

fn check_allowed(command: &str, flag: &str) -> Result<bool, ParseError> {
    // Returns true when the flag takes a value.
    let allowed_value: Vec<&str> = match command {
        "run" => {
            let mut v = VALUE_FLAGS.to_vec();
            v.extend(RUNTIME_VALUE.iter().copied());
            v
        }
        "verify" => {
            let mut v = VALUE_FLAGS.to_vec();
            v.extend(RUNTIME_VALUE.iter().copied());
            // verify takes --runner/--suite but not
            // --affected/--base/--strategy/--select
            v.retain(|f| !matches!(*f, "--base" | "--strategy" | "--select"));
            v
        }
        "wrap" => {
            let mut v = VALUE_FLAGS.to_vec();
            v.extend(RUNTIME_VALUE.iter().copied());
            v.retain(|f| {
                matches!(
                    *f,
                    "--root"
                        | "--state-dir"
                        | "--color"
                        | "--timeout"
                        | "--idle-timeout"
                        | "--summary-max-bytes"
                        | "--max-raw-bytes"
                )
            });
            v
        }
        "plan" => VALUE_FLAGS
            .iter()
            .copied()
            .filter(|f| {
                matches!(
                    *f,
                    "--root" | "--state-dir" | "--color" | "--runner" | "--base" | "--select"
                )
            })
            .collect(),
        "status" => VALUE_FLAGS
            .iter()
            .copied()
            .filter(|f| {
                matches!(
                    *f,
                    "--root" | "--state-dir" | "--color" | "--runner" | "--suite"
                )
            })
            .collect(),
        "raw" => VALUE_FLAGS
            .iter()
            .copied()
            .filter(|f| {
                matches!(
                    *f,
                    "--root" | "--state-dir" | "--color" | "--stream" | "--offset" | "--len"
                )
            })
            .collect(),
        "failures" => VALUE_FLAGS
            .iter()
            .copied()
            .filter(|f| matches!(*f, "--root" | "--state-dir" | "--color" | "--page"))
            .collect(),
        "detail" => VALUE_FLAGS
            .iter()
            .copied()
            .filter(|f| {
                matches!(
                    *f,
                    "--root" | "--state-dir" | "--color" | "--offset" | "--limit"
                )
            })
            .collect(),
        "history" => VALUE_FLAGS
            .iter()
            .copied()
            .filter(|f| {
                matches!(
                    *f,
                    "--root" | "--state-dir" | "--color" | "--test" | "--group" | "--limit"
                )
            })
            .collect(),
        "export" => VALUE_FLAGS
            .iter()
            .copied()
            .filter(|f| {
                matches!(
                    *f,
                    "--root" | "--state-dir" | "--color" | "--format" | "--out"
                )
            })
            .collect(),
        _ => VALUE_FLAGS
            .iter()
            .copied()
            .filter(|f| matches!(*f, "--root" | "--state-dir" | "--color"))
            .collect(),
    };
    let allowed_bool: Vec<&str> = match command {
        "run" => {
            let mut v = vec![
                "--json",
                "--quiet",
                "--affected",
                "--allow-unverified",
                "--explain",
                "--plugin",
                "--no-cache",
            ];
            v.extend(RUNTIME_BOOL.iter().copied());
            v
        }
        "verify" => {
            let mut v = vec!["--json", "--quiet", "--explain", "--no-doctests"];
            v.extend(RUNTIME_BOOL.iter().copied());
            v
        }
        "wrap" => vec!["--json", "--quiet"],
        "trust" => vec!["--json", "--quiet", "--revoke"],
        "raw" => vec!["--json", "--quiet", "--unredacted"],
        "rerun" => vec!["--json", "--quiet", "--allow-unverified"],
        "mcp" => vec!["--quiet"],
        _ => vec!["--json", "--quiet"],
    };
    if allowed_value.contains(&flag) {
        return Ok(true);
    }
    if allowed_bool.contains(&flag) {
        return Ok(false);
    }
    // Command-specific rejections with targeted hints.
    let hint = match (command, flag) {
        ("verify", "--plugin") => "verify never loads plugins",
        ("verify", "--allow-unverified") => {
            "--allow-unverified is rejected on verify (see run/rerun)"
        }
        ("status", "--allow-unverified") => "--allow-unverified is rejected on status",
        _ => "",
    };
    Err(ParseError::new(
        command,
        format!("unknown flag {flag} for {command}"),
        if hint.is_empty() {
            usage_for(command)
        } else {
            hint.to_owned()
        },
    ))
}

fn split_flag(token: &str) -> (&str, Option<String>) {
    match token.split_once('=') {
        Some((name, value)) => (name, Some(value.to_owned())),
        None => (token, None),
    }
}

fn parse_usize(command: &str, flag: &str, value: &str) -> Result<usize, ParseError> {
    value.trim().parse::<usize>().map_err(|_| {
        ParseError::new(
            command,
            format!("bad value for {flag}: {value:?}"),
            usage_for(command),
        )
    })
}

fn apply_value(parsed: &mut Parsed, flag: &str, value: String) -> Result<(), ParseError> {
    let command = parsed.command.clone();
    let bad = |message: String| ParseError::new(&command, message, usage_for(&command));
    match flag {
        "--root" => parsed.root = Some(PathBuf::from(value)),
        "--state-dir" => parsed.state_dir = Some(PathBuf::from(value)),
        "--color" => {
            parsed.color = Some(match value.as_str() {
                "never" => Color::Never,
                "auto" => Color::Auto,
                "always" => Color::Always,
                other => return Err(bad(format!("bad --color {other:?}"))),
            });
        }
        "--runner" => parsed.runner = Some(value),
        "--suite" => parsed.suite = Some(value),
        "--base" => parsed.base = Some(value),
        "--strategy" => {
            if value != "failed-first" {
                return Err(bad(format!("unknown --strategy {value:?}")));
            }
            parsed.strategy = Some(value);
        }
        "--select" => {
            // P7 (ADR-024): only `coverage` is defined, and the
            // tier is deferred (always Full). Opt-in only.
            if value != "coverage" {
                return Err(bad(format!(
                    "unknown --select {value:?} (only coverage is defined)"
                )));
            }
            parsed.select = Some(value);
        }
        "--timeout" => {
            parsed.timeout = Some(parse_duration(&value).ok_or_else(|| {
                bad(format!(
                    "bad duration for --timeout: {value:?} (use 90s|5m|1h)"
                ))
            })?);
        }
        "--idle-timeout" => {
            parsed.idle_timeout = Some(parse_duration(&value).ok_or_else(|| {
                bad(format!(
                    "bad duration for --idle-timeout: {value:?} (use 90s|5m|1h)"
                ))
            })?);
        }
        "--summary-max-bytes" => {
            let n = parse_usize(&command, flag, &value)?;
            if n < 1024 {
                return Err(bad("--summary-max-bytes minimum is 1024".to_owned()));
            }
            parsed.summary_max_bytes = Some(n);
        }
        "--max-raw-bytes" => {
            parsed.max_raw_bytes = Some(
                parse_size(&value)
                    .ok_or_else(|| bad(format!("bad size for --max-raw-bytes: {value:?}")))?,
            );
        }
        "--flaky" => {
            parsed.flaky_pass = Some(match value.as_str() {
                "pass" => true,
                "fail" => false,
                other => return Err(bad(format!("bad --flaky {other:?} (fail|pass)"))),
            });
        }
        "--isolate" => {
            parsed.isolate_cgroup = match value.as_str() {
                "none" => false,
                "cgroup" => true,
                other => return Err(bad(format!("bad --isolate {other:?} (none|cgroup)"))),
            };
        }
        "--page" => parsed.page = Some(parse_usize(&command, flag, &value)?),
        "--offset" => parsed.offset = Some(parse_usize(&command, flag, &value)?),
        "--limit" => parsed.limit = Some(parse_usize(&command, flag, &value)?),
        "--len" => parsed.len = Some(parse_usize(&command, flag, &value)?),
        "--stream" => parsed.stream = Some(value),
        "--test" => parsed.test = Some(value),
        "--group" => parsed.group = Some(value),
        "--rank-hint" => parsed.rank_hint = Some(PathBuf::from(value)),
        "--format" => {
            // P9 sink formats: jsonl shipped; otlp deferred
            // (ADR-026) — rejected here, never a partial sink.
            if value != "jsonl" {
                return Err(bad(format!(
                    "unknown --format {value:?} (only jsonl is shipped; otlp is deferred per ADR-026)"
                )));
            }
            parsed.format = Some(value);
        }
        "--out" => parsed.out = Some(PathBuf::from(value)),
        _ => return Err(bad(format!("unknown flag {flag}"))),
    }
    Ok(())
}

fn apply_bool(parsed: &mut Parsed, flag: &str) -> Result<(), ParseError> {
    match flag {
        "--json" => parsed.json = true,
        "--quiet" => parsed.quiet = true,
        "--affected" => parsed.affected = true,
        "--allow-unverified" => parsed.allow_unverified = true,
        "--allow-empty" => parsed.allow_empty = true,
        "--no-cache" => parsed.no_cache = true,
        "--sweep-orphans" => parsed.sweep_orphans = true,
        "--explain" => parsed.explain = true,
        "--plugin" => parsed.plugin = true,
        "--no-doctests" => parsed.no_doctests = true,
        "--revoke" => parsed.revoke = true,
        "--unredacted" => parsed.unredacted = true,
        other => {
            return Err(ParseError::new(
                &parsed.command,
                format!("unknown flag {other}"),
                usage_for(&parsed.command),
            ));
        }
    }
    Ok(())
}

fn validate_positionals(parsed: &Parsed) -> Result<(), ParseError> {
    let command = parsed.command.as_str();
    let count = parsed.positionals.len();
    let bad = |message: String| ParseError::new(command, message, usage_for(command));
    match command {
        "cancel" | "detail" | "raw" => {
            if count != 1 {
                return Err(bad(format!("{command} needs exactly one argument")));
            }
        }
        "failures" | "rerun" | "export" => {
            if count > 1 {
                return Err(bad(format!("{command} takes at most one run reference")));
            }
        }
        "run" | "verify" | "wrap" | "plan" | "status" | "trust" | "history" | "flaky" | "gc"
        | "reindex" | "doctor" | "mcp"
            if count > 0 =>
        {
            return Err(bad(format!(
                "{command} takes no positional arguments (use -- for runner args)"
            )));
        }
        _ => {}
    }
    if command == "raw" && parsed.stream.is_none() {
        return Err(bad("--stream stdout|stderr is required".to_owned()));
    }
    if command == "verify" && parsed.suite.is_some() && !parsed.runner_args.is_empty() {
        return Err(ParseError::new(
            command,
            "verify --suite cannot be combined with trailing runner args",
            "choose a suite or explicit runner args",
        ));
    }
    if command == "run" && parsed.runner.is_some() && parsed.suite.is_some() {
        return Err(ParseError::new(
            command,
            "--runner and --suite are mutually exclusive",
            "pass exactly one of --runner/--suite",
        ));
    }
    if parsed.select.is_some() && parsed.strategy.is_some() {
        return Err(ParseError::new(
            command,
            "--select=coverage cannot be combined with --strategy failed-first",
            "drop one of the two",
        ));
    }
    if command == "wrap" && parsed.runner_args.is_empty() {
        return Err(bad("wrap needs a command after --".to_owned()));
    }
    if (parsed.format.is_some() || parsed.out.is_some()) && command != "export" {
        return Err(bad("--format/--out are only valid on export".to_owned()));
    }
    Ok(())
}

/// Executables agents type when they mean `run -- <cmd>`:
/// `fasttest cargo test`, `fasttest run pytest -x` (ADR-030).
fn is_runner_word(token: &str) -> bool {
    let base = token.rsplit('/').next().unwrap_or(token);
    matches!(
        base,
        "cargo"
            | "igl"
            | "pytest"
            | "py.test"
            | "python"
            | "python3"
            | "uv"
            | "go"
            | "npx"
            | "pnpm"
            | "npm"
            | "yarn"
            | "bun"
            | "bunx"
            | "vitest"
            | "jest"
            | "tsc"
            | "eslint"
            | "ruff"
            | "mvn"
            | "gradle"
            | "gradlew"
            | "dotnet"
            | "playwright"
    )
}

/// Parse `args` (argv including program name at index 0).
pub fn parse(args: &[OsString]) -> Result<ParseOutcome, ParseError> {
    let tokens: Vec<String> = args
        .iter()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let raw_args: Vec<OsString> = args.iter().skip(1).cloned().collect();
    if tokens.is_empty() {
        return Err(ParseError::new(
            "fasttest",
            "missing command",
            "run `fasttest --help` for the command list",
        ));
    }
    // Command token: first token not starting with '-', or --help/-h/help.
    let mut command: Option<String> = None;
    let mut command_idx = 0usize;
    let mut skip_value = false;
    for (i, token) in tokens.iter().enumerate() {
        if std::mem::take(&mut skip_value) {
            // Value of a leading `--root X` / `--state-dir X` /
            // `--color X`: pass 1 below parses it.
            continue;
        }
        if matches!(token.as_str(), "--root" | "--state-dir" | "--color") {
            skip_value = true;
            continue;
        }
        if token == "--help" || token == "-h" {
            return Ok(ParseOutcome::Help(command.clone()));
        }
        if token == "help" {
            let topic = tokens.get(i + 1).cloned();
            return Ok(ParseOutcome::Help(topic));
        }
        if !token.starts_with('-') {
            command = Some(token.clone());
            command_idx = i;
            break;
        }
        if token != "--root"
            && token != "--state-dir"
            && token != "--color"
            && !token.starts_with("--root=")
            && !token.starts_with("--state-dir=")
            && !token.starts_with("--color=")
            && token != "--quiet"
        {
            return Err(ParseError::new(
                "fasttest",
                format!("unknown global flag {token}"),
                "run `fasttest --help` for the command list",
            ));
        }
    }
    let Some(command) = command else {
        return Err(ParseError::new(
            "fasttest",
            "missing command",
            "run `fasttest --help` for the command list",
        ));
    };
    if is_runner_word(&command) {
        // `fasttest <runner> ...` == `fasttest run -- <runner> ...`.
        let mut rewritten: Vec<OsString> = args[..=command_idx].to_vec();
        rewritten.push(OsString::from("run"));
        rewritten.push(OsString::from("--"));
        rewritten.extend(args[command_idx + 1..].iter().cloned());
        return parse(&rewritten);
    }
    if !super::help::COMMANDS.contains(&command.as_str()) {
        return Err(ParseError::new(
            &command,
            format!("unknown command {command:?}"),
            "run `fasttest --help` for the command list",
        ));
    }
    let mut parsed = Parsed {
        command: command.clone(),
        ..Parsed::default()
    };
    // Pass 1: leading globals before the command token.
    let mut i = 0usize;
    while i < command_idx {
        let token = &tokens[i];
        let (flag, inline) = split_flag(token);
        if flag == "--quiet" {
            parsed.quiet = true;
            i += 1;
            continue;
        }
        let value = match inline {
            Some(v) => v,
            None => {
                i += 1;
                tokens.get(i).cloned().ok_or_else(|| {
                    ParseError::new(
                        &command,
                        format!("{flag} needs a value"),
                        usage_for(&command),
                    )
                })?
            }
        };
        apply_value(&mut parsed, flag, value)?;
        i += 1;
    }
    // Pass 2: after the command.
    let mut i = command_idx + 1;
    let mut after_dd = false;
    while i < tokens.len() {
        if after_dd {
            parsed.runner_args.push(raw_args[i].clone());
            i += 1;
            continue;
        }
        let token = tokens[i].clone();
        if token == "--" {
            if !matches!(command.as_str(), "run" | "verify" | "wrap") {
                return Err(ParseError::new(
                    &command,
                    format!("-- is not valid for {command}"),
                    usage_for(&command),
                ));
            }
            after_dd = true;
            i += 1;
            continue;
        }
        if token == "--help" || token == "-h" {
            return Ok(ParseOutcome::Help(Some(command.clone())));
        }
        if matches!(command.as_str(), "run" | "verify")
            && parsed.positionals.is_empty()
            && is_runner_word(&token)
        {
            // `fasttest run cargo test ...`: the runner command and
            // everything after it are runner args, as after `--`.
            after_dd = true;
            continue;
        }
        if !token.starts_with('-') || token == "-" {
            parsed.positionals.push(token);
            i += 1;
            continue;
        }
        let (flag, inline) = split_flag(&token);
        let takes_value = check_allowed(&command, flag)?;
        if takes_value {
            let value = match inline {
                Some(v) => v,
                None => {
                    i += 1;
                    tokens.get(i).cloned().ok_or_else(|| {
                        ParseError::new(
                            &command,
                            format!("{flag} needs a value"),
                            usage_for(&command),
                        )
                    })?
                }
            };
            apply_value(&mut parsed, flag, value)?;
        } else {
            // --plugin takes an optional path value in both forms.
            if inline.is_some() && flag != "--plugin" {
                return Err(ParseError::new(
                    &command,
                    format!("{flag} does not take a value"),
                    usage_for(&command),
                ));
            }
            apply_bool(&mut parsed, flag)?;
            if flag == "--plugin" {
                if let Some(v) = inline.clone() {
                    // `--plugin=<path>` form.
                    parsed.plugin_path = Some(v);
                } else if tokens.get(i + 1).is_some_and(|next| !next.starts_with('-')) {
                    // Optional plugin path value.
                    i += 1;
                    parsed.plugin_path = tokens.get(i).cloned();
                }
            }
        }
        i += 1;
    }
    validate_positionals(&parsed)?;
    route_unknown_program_to_wrap(&mut parsed);
    Ok(ParseOutcome::Cmd(Box::new(parsed)))
}

/// `run -- python3 -m unittest ...`: the user named a program no
/// adapter parses. Falling back to the root runner would hand that
/// argv to it as arguments (`pytest python3 -m unittest`), so run
/// the command as given under `wrap` (ADR-030).
fn route_unknown_program_to_wrap(parsed: &mut Parsed) {
    let names_program = parsed
        .runner_args
        .first()
        .is_some_and(|a| is_runner_word(&a.to_string_lossy()));
    if matches!(parsed.command.as_str(), "run" | "verify")
        && names_program
        && parsed.runner.is_none()
        && parsed.suite.is_none()
        && !parsed.affected
        && parsed.select.is_none()
        && parsed.strategy.is_none()
        && crate::service::infer_framework_from_args(&parsed.runner_args).is_none()
    {
        parsed.command = "wrap".to_owned();
    }
}
