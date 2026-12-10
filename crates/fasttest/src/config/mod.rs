//! `fasttest.toml` configuration (CONTRACTS §4, ADR-020):
//! root discovery, unknown-key validation (`x_` keys allowed),
//! env mapping `FASTTEST_<SECTION>_<KEY>` (flattened, uppercased),
//! precedence CLI > env > file > default, repo trust records and
//! the duration/size parsers shared with the CLI.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};

/// One configuration failure (CLI maps it to exit 2 with
/// `code`, `config_invalid` unless a more specific code applies,
/// e.g. `config_untrusted` for a repo-file plugin path, T1b).
#[derive(Debug, Clone)]
pub struct ConfigError {
    pub code: &'static str,
    pub message: String,
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for ConfigError {}

fn err(message: impl Into<String>) -> ConfigError {
    ConfigError {
        code: "config_invalid",
        message: message.into(),
    }
}

fn err_code(code: &'static str, message: impl Into<String>) -> ConfigError {
    ConfigError {
        code,
        message: message.into(),
    }
}

/// CLI-side overrides (highest precedence). `None` means "not given
/// on the command line" and falls through to env/file/default.
#[derive(Debug, Clone, Default)]
pub struct CliOverrides {
    pub timeout: Option<Duration>,
    pub summary_max_bytes: Option<usize>,
    pub max_raw_bytes: Option<u64>,
    /// `--flaky pass` => `Some(true)`, `--flaky fail` => `Some(false)`.
    pub flaky_pass: Option<bool>,
    /// `--sweep-orphans` seen on the command line.
    pub sweep_orphans: bool,
    /// `--rank-hint <path>` (ADR-016 sidecar; CLI or user-global
    /// config only, never repo `fasttest.toml`, never MCP).
    pub sidecar: Option<PathBuf>,
}

/// Effective configuration after merging every layer.
#[derive(Debug, Clone)]
pub struct Config {
    /// Resolved repository root.
    #[allow(dead_code)]
    pub root: PathBuf,
    /// `<root>/fasttest.toml` when it exists.
    pub config_path: Option<PathBuf>,
    pub default_runner: Option<String>,
    pub vendored: Vec<String>,
    /// `[suites.<name>] argv` from the file (env may override an
    /// existing suite's argv, never create one).
    pub suites: BTreeMap<String, Vec<String>>,
    /// Suite names defined by the repo `fasttest.toml` (as opposed
    /// to the trusted user-global config). The MCP trust gate
    /// (ADR-012/T1b) requires `fasttest trust` for exactly these.
    pub repo_suites: Vec<String>,
    pub timeout: Duration,
    pub grace: Duration,
    pub max_raw_bytes: u64,
    pub summary_max_bytes: usize,
    pub mcp_soft_deadline: Duration,
    pub flaky_pass: bool,
    pub sweep_orphans: bool,
    pub max_active_runs: usize,
    pub always_full_globs: Vec<String>,
    pub max_changed_ratio: f64,
    pub retention_max_runs: usize,
    pub retention_max_raw: u64,
    pub retention_results_runs: usize,
    pub redact_extra_patterns: Vec<String>,
    pub redact_env_allowlist: Vec<String>,
    /// `[runner.<name>] args` from the file.
    pub runner_args: BTreeMap<String, Vec<String>>,
    /// `[run] plugin` from the **user-global** config only
    /// (CONTRACTS §4/T1b): `Some(path)` requests reporter plugins
    /// (empty path = stock reporters), `None` = not requested.
    /// A repo `fasttest.toml` carrying the key is rejected with
    /// `config_untrusted`; there is no env mapping.
    pub plugin: Option<String>,
    /// `[run] sidecar` from the **user-global** config only
    /// (CONTRACTS §4/T1b): RankHint sidecar path. A repo
    /// `fasttest.toml` carrying the key is rejected with
    /// `config_untrusted`; there is no env mapping.
    pub sidecar: Option<PathBuf>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            root: PathBuf::new(),
            config_path: None,
            default_runner: None,
            vendored: Vec::new(),
            suites: BTreeMap::new(),
            repo_suites: Vec::new(),
            timeout: Duration::from_secs(30 * 60),
            grace: Duration::from_secs(2),
            max_raw_bytes: 64 * 1024 * 1024,
            summary_max_bytes: 4096,
            mcp_soft_deadline: Duration::from_secs(50),
            flaky_pass: false,
            sweep_orphans: false,
            max_active_runs: 1,
            // CONTRACTS §4 example defaults.
            always_full_globs: vec!["fixtures/**".to_owned(), "**/*.snap".to_owned()],
            max_changed_ratio: 0.30,
            retention_max_runs: 100,
            retention_max_raw: 1024 * 1024 * 1024,
            retention_results_runs: 1000,
            redact_extra_patterns: Vec::new(),
            redact_env_allowlist: Vec::new(),
            runner_args: BTreeMap::new(),
            plugin: None,
            sidecar: None,
        }
    }
}

/// Parse a CONTRACTS duration: `90s`, `5m`, `1h` (suffix required).
pub fn parse_duration(s: &str) -> Option<Duration> {
    let t = s.trim();
    let (num, mult) = [('s', 1u64), ('m', 60), ('h', 3600)]
        .into_iter()
        .find_map(|(suf, m)| t.strip_suffix(suf).map(|n| (n, m)))?;
    let num = num.trim();
    if num.is_empty() || !num.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let secs: u64 = num.parse().ok()?;
    let total = secs.checked_mul(mult)?;
    // Cap at 1 year so `Instant::now() + duration` can never overflow.
    const MAX_DURATION_SECS: u64 = 365 * 86_400;
    if total > MAX_DURATION_SECS {
        return None;
    }
    Some(Duration::from_secs(total))
}

/// Parse a size: plain bytes, or `64KiB` / `64MiB` / `1GiB` /
/// `64KB` / `64MB` / `1GB` / `512B`.
pub fn parse_size(s: &str) -> Option<u64> {
    let t = s.trim();
    let (num, mult): (&str, u64) = [
        ("KiB", 1024u64),
        ("MiB", 1024 * 1024),
        ("GiB", 1024 * 1024 * 1024),
        ("KB", 1000),
        ("MB", 1000 * 1000),
        ("GB", 1000 * 1000 * 1000),
        ("B", 1),
    ]
    .into_iter()
    .find_map(|(suf, m)| t.strip_suffix(suf).map(|n| (n, m)))
    .unwrap_or((t, 1));
    let num = num.trim();
    if num.is_empty() || !num.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let v: u64 = num.parse().ok()?;
    v.checked_mul(mult)
}

const KNOWN_MANIFESTS: &[&str] = &[
    "Cargo.toml",
    "pyproject.toml",
    "setup.py",
    "package.json",
    "go.mod",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
];

fn dir_has_marker(dir: &Path) -> bool {
    dir.join("fasttest.toml").exists()
        || dir.join(".git").exists()
        || KNOWN_MANIFESTS.iter().any(|m| dir.join(m).exists())
}

/// Resolve the repository root: explicit `--root` (must exist),
/// else the nearest ancestor of `start` holding `fasttest.toml`,
/// `.git`, or a known manifest, else `start` itself.
pub fn discover_root(start: &Path, explicit: Option<&Path>) -> Result<PathBuf, ConfigError> {
    if let Some(root) = explicit {
        let meta =
            std::fs::metadata(root).map_err(|e| err(format!("root {}: {e}", root.display())))?;
        if meta.is_file() {
            return Ok(root
                .parent()
                .map_or_else(|| PathBuf::from("/"), Path::to_path_buf));
        }
        if !meta.is_dir() {
            return Err(err(format!("root {} is not a directory", root.display())));
        }
        return Ok(root.to_path_buf());
    }
    let mut cur: Option<&Path> = Some(start);
    while let Some(dir) = cur {
        if dir_has_marker(dir) {
            return Ok(dir.to_path_buf());
        }
        cur = dir.parent();
    }
    Ok(start.to_path_buf())
}

fn is_x_key(key: &str) -> bool {
    key.starts_with("x_")
}

fn check_keys(table: &toml::Table, allowed: &[&str], where_: &str) -> Result<(), ConfigError> {
    for key in table.keys() {
        if is_x_key(key) {
            continue;
        }
        if !allowed.contains(&key.as_str()) {
            return Err(err(format!("unknown config key {where_}.{key}")));
        }
    }
    Ok(())
}

fn as_table<'a>(value: &'a toml::Value, where_: &str) -> Result<&'a toml::Table, ConfigError> {
    value
        .as_table()
        .ok_or_else(|| err(format!("config {where_} must be a table")))
}

fn get_string(table: &toml::Table, key: &str, where_: &str) -> Result<Option<String>, ConfigError> {
    match table.get(key) {
        None => Ok(None),
        Some(v) => v
            .as_str()
            .map(|s| Some(s.to_owned()))
            .ok_or_else(|| err(format!("config {where_}.{key} must be a string"))),
    }
}

fn get_strings(
    table: &toml::Table,
    key: &str,
    where_: &str,
) -> Result<Option<Vec<String>>, ConfigError> {
    match table.get(key) {
        None => Ok(None),
        Some(v) => {
            let arr = v
                .as_array()
                .ok_or_else(|| err(format!("config {where_}.{key} must be an array")))?;
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                out.push(
                    item.as_str()
                        .ok_or_else(|| {
                            err(format!("config {where_}.{key} entries must be strings"))
                        })?
                        .to_owned(),
                );
            }
            Ok(Some(out))
        }
    }
}

fn get_duration(
    table: &toml::Table,
    key: &str,
    where_: &str,
) -> Result<Option<Duration>, ConfigError> {
    match get_string(table, key, where_)? {
        None => Ok(None),
        Some(s) => parse_duration(&s)
            .map(Some)
            .ok_or_else(|| err(format!("config {where_}.{key} bad duration {s:?}"))),
    }
}

fn get_size(table: &toml::Table, key: &str, where_: &str) -> Result<Option<u64>, ConfigError> {
    match get_string(table, key, where_)? {
        None => Ok(None),
        Some(s) => parse_size(&s)
            .map(Some)
            .ok_or_else(|| err(format!("config {where_}.{key} bad size {s:?}"))),
    }
}

fn get_usize(table: &toml::Table, key: &str, where_: &str) -> Result<Option<usize>, ConfigError> {
    match table.get(key) {
        None => Ok(None),
        Some(v) => v
            .as_integer()
            .filter(|n| *n >= 0)
            .map(|n| Some(n as usize))
            .ok_or_else(|| {
                err(format!(
                    "config {where_}.{key} must be a non-negative integer"
                ))
            }),
    }
}

fn get_bool(table: &toml::Table, key: &str, where_: &str) -> Result<Option<bool>, ConfigError> {
    match table.get(key) {
        None => Ok(None),
        Some(v) => v
            .as_bool()
            .map(Some)
            .ok_or_else(|| err(format!("config {where_}.{key} must be a boolean"))),
    }
}

/// Env var name for a config path segment (uppercased, non-alnum
/// folded to `_`).
fn env_segment(segment: &str) -> String {
    segment
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect()
}

fn env_list(env: &BTreeMap<String, String>, key: &str) -> Option<Vec<String>> {
    env.get(key).map(|v| {
        v.split(',')
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect()
    })
}

/// Load the effective config for `root`: file `<root>/fasttest.toml`
/// (when present), then `env` overrides, then `cli` overrides.
/// `env` is injected so tests never mutate process state.
/// User-global config path: `${XDG_CONFIG_HOME:-~/.config}/
/// fasttest/config.toml` (CONTRACTS §4). Trusted by definition
/// (ADR-012): suites defined only here run over MCP without
/// `fasttest trust`.
pub fn user_global_config_path() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(xdg).join("fasttest").join("config.toml"));
    }
    let home = std::env::var_os("HOME").filter(|v| !v.is_empty())?;
    Some(
        PathBuf::from(home)
            .join(".config")
            .join("fasttest")
            .join("config.toml"),
    )
}

fn apply_file_path(
    cfg: &mut Config,
    path: &Path,
    trusted: bool,
) -> Result<Vec<String>, ConfigError> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| err(format!("reading {}: {e}", path.display())))?;
    let doc: toml::Value = text
        .parse::<toml::Table>()
        .map(toml::Value::Table)
        .map_err(|e| err(format!("{}: {e}", path.display())))?;
    apply_file(cfg, &doc, trusted)
}

pub fn load(
    root: &Path,
    cli: &CliOverrides,
    env: &[(String, String)],
) -> Result<Config, ConfigError> {
    let mut cfg = Config {
        root: root.to_path_buf(),
        ..Config::default()
    };
    let env_map: BTreeMap<String, String> = env.iter().cloned().collect();
    // Trusted user-global layer first (defaults), then the repo
    // file (overrides scalars and same-named suites; its suite
    // names are recorded for the MCP trust gate).
    if let Some(global) = user_global_config_path()
        && global.is_file()
    {
        apply_file_path(&mut cfg, &global, true)?;
    }
    let path = root.join("fasttest.toml");
    if path.is_file() {
        cfg.config_path = Some(path.clone());
        cfg.repo_suites = apply_file_path(&mut cfg, &path, false)?;
    }
    apply_env(&mut cfg, &env_map)?;
    apply_cli(&mut cfg, cli);
    Ok(cfg)
}

fn apply_file(
    cfg: &mut Config,
    doc: &toml::Value,
    trusted: bool,
) -> Result<Vec<String>, ConfigError> {
    let mut suite_names: Vec<String> = Vec::new();
    let top = as_table(doc, "")?;
    check_keys(
        top,
        &[
            "project",
            "suites",
            "run",
            "select",
            "retention",
            "redact",
            "runner",
        ],
        "",
    )?;
    if let Some(v) = top.get("project") {
        let t = as_table(v, "project")?;
        check_keys(t, &["default_runner", "vendored"], "project")?;
        if let Some(s) = get_string(t, "default_runner", "project")? {
            cfg.default_runner = Some(s);
        }
        if let Some(list) = get_strings(t, "vendored", "project")? {
            cfg.vendored = list;
        }
    }
    if let Some(v) = top.get("suites") {
        let t = as_table(v, "suites")?;
        for (name, suite) in t {
            if is_x_key(name) {
                continue;
            }
            let st = as_table(suite, &format!("suites.{name}"))?;
            check_keys(st, &["argv"], &format!("suites.{name}"))?;
            let argv = get_strings(st, "argv", &format!("suites.{name}"))?
                .ok_or_else(|| err(format!("config suites.{name}.argv is required")))?;
            cfg.suites.insert(name.clone(), argv);
            suite_names.push(name.clone());
        }
    }
    if let Some(v) = top.get("run") {
        let t = as_table(v, "run")?;
        check_keys(
            t,
            &[
                "timeout",
                "max_raw_bytes",
                "summary_max_bytes",
                "grace",
                "mcp_soft_deadline",
                "flaky",
                "sweep_orphans",
                "max_active_runs",
                "plugin",
                "sidecar",
            ],
            "run",
        )?;
        // Plugin paths are accepted only from the trusted
        // user-global config or CLI flags (CONTRACTS §4, T1b): a
        // repo fasttest.toml is untrusted for code-loading keys.
        if let Some(v) = t.get("plugin") {
            if !trusted {
                return Err(err_code(
                    "config_untrusted",
                    "run.plugin in repo fasttest.toml rejected (untrusted): \
                     move it to ~/.config/fasttest/config.toml or pass --plugin",
                ));
            }
            match v {
                toml::Value::Boolean(true) => cfg.plugin = Some(String::new()),
                toml::Value::Boolean(false) => cfg.plugin = None,
                toml::Value::String(s) => cfg.plugin = Some(s.clone()),
                _ => {
                    return Err(err("config run.plugin must be a boolean or a path string"));
                }
            }
        }
        // Sidecar paths are code-loading keys, like plugin:
        // accepted only from the trusted user-global config or
        // the CLI flag (CONTRACTS §4, T1b, ADR-016).
        if let Some(v) = t.get("sidecar") {
            if !trusted {
                return Err(err_code(
                    "config_untrusted",
                    "run.sidecar in repo fasttest.toml rejected (untrusted): \
                     move it to ~/.config/fasttest/config.toml or pass --rank-hint",
                ));
            }
            match v {
                toml::Value::String(s) if !s.is_empty() => {
                    cfg.sidecar = Some(PathBuf::from(s));
                }
                toml::Value::Boolean(false) => cfg.sidecar = None,
                _ => {
                    return Err(err("config run.sidecar must be a path string"));
                }
            }
        }
        if let Some(d) = get_duration(t, "timeout", "run")? {
            cfg.timeout = d;
        }
        if let Some(s) = get_size(t, "max_raw_bytes", "run")? {
            cfg.max_raw_bytes = s;
        }
        if let Some(n) = get_usize(t, "summary_max_bytes", "run")? {
            cfg.summary_max_bytes = n;
        }
        if let Some(d) = get_duration(t, "grace", "run")? {
            cfg.grace = d;
        }
        if let Some(d) = get_duration(t, "mcp_soft_deadline", "run")? {
            cfg.mcp_soft_deadline = d;
        }
        if let Some(f) = get_string(t, "flaky", "run")? {
            cfg.flaky_pass = parse_flaky(&f, "run.flaky")?;
        }
        if let Some(b) = get_bool(t, "sweep_orphans", "run")? {
            cfg.sweep_orphans = b;
        }
        if let Some(n) = get_usize(t, "max_active_runs", "run")? {
            cfg.max_active_runs = n;
        }
    }
    if let Some(v) = top.get("select") {
        let t = as_table(v, "select")?;
        check_keys(t, &["always_full_globs", "max_changed_ratio"], "select")?;
        if let Some(list) = get_strings(t, "always_full_globs", "select")? {
            cfg.always_full_globs = list;
        }
        if let Some(f) = t.get("max_changed_ratio") {
            cfg.max_changed_ratio = f
                .as_float()
                .ok_or_else(|| err("config select.max_changed_ratio must be a number"))?;
        }
    }
    if let Some(v) = top.get("retention") {
        let t = as_table(v, "retention")?;
        check_keys(t, &["max_runs", "max_raw", "results_runs"], "retention")?;
        if let Some(n) = get_usize(t, "max_runs", "retention")? {
            cfg.retention_max_runs = n;
        }
        if let Some(s) = get_size(t, "max_raw", "retention")? {
            cfg.retention_max_raw = s;
        }
        if let Some(n) = get_usize(t, "results_runs", "retention")? {
            cfg.retention_results_runs = n;
        }
    }
    if let Some(v) = top.get("redact") {
        let t = as_table(v, "redact")?;
        check_keys(t, &["extra_patterns", "env_allowlist"], "redact")?;
        if let Some(list) = get_strings(t, "extra_patterns", "redact")? {
            cfg.redact_extra_patterns = list;
        }
        if let Some(list) = get_strings(t, "env_allowlist", "redact")? {
            if !trusted {
                return Err(err_code(
                    "config_untrusted",
                    "redact.env_allowlist is not allowed in repo fasttest.toml",
                ));
            }
            cfg.redact_env_allowlist = list;
        }
    }
    if let Some(v) = top.get("runner") {
        let t = as_table(v, "runner")?;
        for (name, runner) in t {
            if is_x_key(name) {
                continue;
            }
            let rt = as_table(runner, &format!("runner.{name}"))?;
            check_keys(rt, &["args"], &format!("runner.{name}"))?;
            if let Some(args) = get_strings(rt, "args", &format!("runner.{name}"))? {
                if !trusted {
                    return Err(err_code(
                        "config_untrusted",
                        format!("runner.{name}.args is not allowed in repo fasttest.toml"),
                    ));
                }
                cfg.runner_args.insert(name.clone(), args);
            }
        }
    }
    suite_names.sort();
    Ok(suite_names)
}

fn parse_flaky(value: &str, where_: &str) -> Result<bool, ConfigError> {
    match value {
        "pass" => Ok(true),
        "fail" => Ok(false),
        other => Err(err(format!(
            "{where_} must be \"fail\" or \"pass\", got {other:?}"
        ))),
    }
}

fn env_duration(
    env: &BTreeMap<String, String>,
    key: &str,
    slot: &mut Duration,
) -> Result<(), ConfigError> {
    if let Some(v) = env.get(key) {
        *slot = parse_duration(v).ok_or_else(|| err(format!("env {key} bad duration {v:?}")))?;
    }
    Ok(())
}

fn env_size(env: &BTreeMap<String, String>, key: &str, slot: &mut u64) -> Result<(), ConfigError> {
    if let Some(v) = env.get(key) {
        *slot = parse_size(v).ok_or_else(|| err(format!("env {key} bad size {v:?}")))?;
    }
    Ok(())
}

fn env_usize(
    env: &BTreeMap<String, String>,
    key: &str,
    slot: &mut usize,
) -> Result<(), ConfigError> {
    if let Some(v) = env.get(key) {
        *slot = v
            .trim()
            .parse::<usize>()
            .map_err(|_| err(format!("env {key} bad integer {v:?}")))?;
    }
    Ok(())
}

fn apply_env(cfg: &mut Config, env: &BTreeMap<String, String>) -> Result<(), ConfigError> {
    if let Some(v) = env.get("FASTTEST_PROJECT_DEFAULT_RUNNER") {
        cfg.default_runner = Some(v.clone());
    }
    if let Some(list) = env_list(env, "FASTTEST_PROJECT_VENDORED") {
        cfg.vendored = list;
    }
    env_duration(env, "FASTTEST_RUN_TIMEOUT", &mut cfg.timeout)?;
    env_size(env, "FASTTEST_RUN_MAX_RAW_BYTES", &mut cfg.max_raw_bytes)?;
    env_usize(
        env,
        "FASTTEST_RUN_SUMMARY_MAX_BYTES",
        &mut cfg.summary_max_bytes,
    )?;
    env_duration(env, "FASTTEST_RUN_GRACE", &mut cfg.grace)?;
    env_duration(
        env,
        "FASTTEST_RUN_MCP_SOFT_DEADLINE",
        &mut cfg.mcp_soft_deadline,
    )?;
    if let Some(v) = env.get("FASTTEST_RUN_FLAKY") {
        cfg.flaky_pass = parse_flaky(v, "FASTTEST_RUN_FLAKY")?;
    }
    if let Some(v) = env.get("FASTTEST_RUN_SWEEP_ORPHANS") {
        cfg.sweep_orphans = match v.trim() {
            "true" | "1" => true,
            "false" | "0" => false,
            other => {
                return Err(err(format!(
                    "env FASTTEST_RUN_SWEEP_ORPHANS bad boolean {other:?}"
                )));
            }
        };
    }
    env_usize(
        env,
        "FASTTEST_RUN_MAX_ACTIVE_RUNS",
        &mut cfg.max_active_runs,
    )?;
    if let Some(list) = env_list(env, "FASTTEST_SELECT_ALWAYS_FULL_GLOBS") {
        cfg.always_full_globs = list;
    }
    if let Some(v) = env.get("FASTTEST_SELECT_MAX_CHANGED_RATIO") {
        cfg.max_changed_ratio = v.trim().parse::<f64>().map_err(|_| {
            err(format!(
                "env FASTTEST_SELECT_MAX_CHANGED_RATIO bad number {v:?}"
            ))
        })?;
    }
    env_usize(
        env,
        "FASTTEST_RETENTION_MAX_RUNS",
        &mut cfg.retention_max_runs,
    )?;
    env_size(
        env,
        "FASTTEST_RETENTION_MAX_RAW",
        &mut cfg.retention_max_raw,
    )?;
    env_usize(
        env,
        "FASTTEST_RETENTION_RESULTS_RUNS",
        &mut cfg.retention_results_runs,
    )?;
    if let Some(list) = env_list(env, "FASTTEST_REDACT_EXTRA_PATTERNS") {
        cfg.redact_extra_patterns = list;
    }
    if let Some(list) = env_list(env, "FASTTEST_REDACT_ENV_ALLOWLIST") {
        cfg.redact_env_allowlist = list;
    }
    // Env may override argv/args of suites/runners the file defines,
    // never create new ones (CONTRACTS §4).
    for key in env.keys() {
        if let Some(rest) = key.strip_prefix("FASTTEST_SUITES_")
            && let Some(name) = rest.strip_suffix("_ARGV")
        {
            let known = cfg.suites.keys().any(|s| env_segment(s) == name);
            if !known {
                return Err(err(format!(
                    "env {key} names undefined suite (env never creates suites)"
                )));
            }
        }
        if let Some(rest) = key.strip_prefix("FASTTEST_RUNNER_")
            && let Some(name) = rest.strip_suffix("_ARGS")
        {
            let known = cfg.runner_args.keys().any(|s| env_segment(s) == name);
            if !known {
                return Err(err(format!(
                    "env {key} names undefined runner (env never creates runners)"
                )));
            }
        }
    }
    let suite_names: Vec<String> = cfg.suites.keys().cloned().collect();
    for name in suite_names {
        let key = format!("FASTTEST_SUITES_{}_ARGV", env_segment(&name));
        if let Some(list) = env_list(env, &key) {
            cfg.suites.insert(name, list);
        }
    }
    let runner_names: Vec<String> = cfg.runner_args.keys().cloned().collect();
    for name in runner_names {
        let key = format!("FASTTEST_RUNNER_{}_ARGS", env_segment(&name));
        if let Some(list) = env_list(env, &key) {
            cfg.runner_args.insert(name, list);
        }
    }
    Ok(())
}

fn apply_cli(cfg: &mut Config, cli: &CliOverrides) {
    if let Some(d) = cli.timeout {
        cfg.timeout = d;
    }
    if let Some(n) = cli.summary_max_bytes {
        cfg.summary_max_bytes = n;
    }
    if let Some(s) = cli.max_raw_bytes {
        cfg.max_raw_bytes = s;
    }
    if let Some(f) = cli.flaky_pass {
        cfg.flaky_pass = f;
    }
    if cli.sweep_orphans {
        cfg.sweep_orphans = true;
    }
    if cli.sidecar.is_some() {
        cfg.sidecar = cli.sidecar.clone();
    }
}

/// SHA-256 hex of `bytes` (trust records, ADR-012).
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Trust record location: `<state_dir>/trust.json`.
pub fn trust_path(state_dir: &Path) -> PathBuf {
    state_dir.join("trust.json")
}

/// Record trust for `config_path` (its current sha256). Returns the digest.
pub fn record_trust(state_dir: &Path, config_path: &Path) -> Result<String, ConfigError> {
    let bytes = std::fs::read(config_path)
        .map_err(|e| err(format!("reading {}: {e}", config_path.display())))?;
    let digest = sha256_hex(&bytes);
    let body = serde_json::json!({
        "config": config_path.to_string_lossy(),
        "sha256": digest,
    })
    .to_string();
    fasttest_store::layout::write_file_0600_atomic(&trust_path(state_dir), body.as_bytes())
        .map_err(|e| err(format!("writing trust record: {e}")))?;
    Ok(digest)
}

/// Remove any trust record.
pub fn revoke_trust(state_dir: &Path) {
    let _ = std::fs::remove_file(trust_path(state_dir));
}

/// Trust state of `config_path` under `state_dir`.
/// (Consumed by the MCP trust gate in P2.)
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustStatus {
    /// Recorded digest matches the current file.
    Trusted,
    /// No record, or the file no longer matches it.
    Untrusted,
    /// No config file exists to trust.
    Missing,
}

impl TrustStatus {
    #[allow(dead_code)]
    pub fn is_trusted(&self) -> bool {
        matches!(self, Self::Trusted)
    }
}

/// Check trust without creating anything.
#[allow(dead_code)]
pub fn trust_status(state_dir: &Path, config_path: &Path) -> TrustStatus {
    if !config_path.is_file() {
        return TrustStatus::Missing;
    }
    let Ok(text) = std::fs::read_to_string(trust_path(state_dir)) else {
        return TrustStatus::Untrusted;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return TrustStatus::Untrusted;
    };
    let Some(recorded) = value.get("sha256").and_then(|v| v.as_str()) else {
        return TrustStatus::Untrusted;
    };
    let record_path = value.get("config").and_then(|v| v.as_str());
    if record_path != Some(config_path.to_string_lossy().as_ref()) {
        return TrustStatus::Untrusted;
    }
    let Ok(bytes) = std::fs::read(config_path) else {
        return TrustStatus::Missing;
    };
    if sha256_hex(&bytes) == recorded {
        TrustStatus::Trusted
    } else {
        TrustStatus::Untrusted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("fasttest-config-test-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("mkdir {dir:?}: {e}"));
        dir
    }

    fn write(dir: &Path, name: &str, body: &str) {
        std::fs::write(dir.join(name), body).unwrap_or_else(|e| panic!("write {name}: {e}"));
    }

    #[test]
    fn duration_forms() {
        assert_eq!(parse_duration("90s"), Some(Duration::from_secs(90)));
        assert_eq!(parse_duration("5m"), Some(Duration::from_secs(300)));
        assert_eq!(parse_duration("1h"), Some(Duration::from_secs(3600)));
        assert_eq!(parse_duration("90"), None);
        assert_eq!(parse_duration("-5s"), None);
        assert_eq!(parse_duration("1.5h"), None);
        assert_eq!(parse_duration(""), None);
        assert_eq!(parse_duration("10x"), None);
        assert_eq!(parse_duration("s"), None);
    }

    #[test]
    fn size_forms() {
        assert_eq!(parse_size("1024"), Some(1024));
        assert_eq!(parse_size("64MiB"), Some(64 * 1024 * 1024));
        assert_eq!(parse_size("1GiB"), Some(1024 * 1024 * 1024));
        assert_eq!(parse_size("64MB"), Some(64 * 1000 * 1000));
        assert_eq!(parse_size("512B"), Some(512));
        assert_eq!(parse_size("big"), None);
    }

    #[test]
    fn precedence_cli_over_env_over_file_over_default() {
        let dir = tmpdir("prec");
        write(
            &dir,
            "fasttest.toml",
            "[run]\ntimeout = \"5m\"\nsummary_max_bytes = 2048\n",
        );
        let env = vec![
            ("FASTTEST_RUN_TIMEOUT".to_owned(), "90s".to_owned()),
            (
                "FASTTEST_RUN_SUMMARY_MAX_BYTES".to_owned(),
                "3072".to_owned(),
            ),
        ];
        let cfg =
            load(&dir, &CliOverrides::default(), &env).unwrap_or_else(|e| panic!("load: {e}"));
        assert_eq!(cfg.timeout, Duration::from_secs(90));
        assert_eq!(cfg.summary_max_bytes, 3072);
        let cli = CliOverrides {
            timeout: Some(Duration::from_secs(45)),
            ..CliOverrides::default()
        };
        let cfg = load(&dir, &cli, &env).unwrap_or_else(|e| panic!("load: {e}"));
        assert_eq!(cfg.timeout, Duration::from_secs(45));
        // File layer alone, then defaults alone.
        let cfg = load(&dir, &CliOverrides::default(), &[]).unwrap_or_else(|e| panic!("load: {e}"));
        assert_eq!(cfg.timeout, Duration::from_secs(300));
        assert_eq!(cfg.max_raw_bytes, 64 * 1024 * 1024);
    }

    #[test]
    fn unknown_keys_error_x_keys_allowed() {
        let dir = tmpdir("unknown");
        write(&dir, "fasttest.toml", "[run]\ntypo_key = \"1s\"\n");
        assert!(load(&dir, &CliOverrides::default(), &[]).is_err());
        write(
            &dir,
            "fasttest.toml",
            "x_note = \"hi\"\n[run]\nx_custom = 3\ntimeout = \"90s\"\n",
        );
        let cfg = load(&dir, &CliOverrides::default(), &[]).unwrap_or_else(|e| panic!("load: {e}"));
        assert_eq!(cfg.timeout, Duration::from_secs(90));
    }

    #[test]
    fn plugin_key_trusted_global_only_repo_rejected() {
        // Repo fasttest.toml: plugin paths are code-loading keys,
        // rejected as config_untrusted (T1b, VAL-PLUGIN-004).
        let dir = tmpdir("pluginrepo");
        write(&dir, "fasttest.toml", "[run]\nplugin = \"/tmp/x.py\"\n");
        let e = load(&dir, &CliOverrides::default(), &[])
            .err()
            .unwrap_or_else(|| panic!("repo plugin key must be rejected"));
        assert_eq!(e.code, "config_untrusted");

        // Trusted (user-global) layer: bool and string forms apply.
        let doc: toml::Value = "[run]\nplugin = true\n"
            .parse::<toml::Table>()
            .map(toml::Value::Table)
            .unwrap_or_else(|e| panic!("parse: {e}"));
        let mut cfg = Config::default();
        apply_file(&mut cfg, &doc, true).unwrap_or_else(|e| panic!("apply: {e}"));
        assert_eq!(cfg.plugin, Some(String::new()));
        let doc: toml::Value = "[run]\nplugin = \"/tmp/p.py\"\n"
            .parse::<toml::Table>()
            .map(toml::Value::Table)
            .unwrap_or_else(|e| panic!("parse: {e}"));
        apply_file(&mut cfg, &doc, true).unwrap_or_else(|e| panic!("apply: {e}"));
        assert_eq!(cfg.plugin, Some("/tmp/p.py".to_owned()));
        // Untrusted application of the same document errors.
        let mut cfg2 = Config::default();
        assert!(apply_file(&mut cfg2, &doc, false).is_err());
    }

    #[test]
    fn sidecar_key_trusted_global_only_repo_rejected() {
        // Repo fasttest.toml: sidecar paths are code-loading
        // keys, rejected as config_untrusted (T1b, VAL-ECO-003).
        let dir = tmpdir("sidecarrepo");
        write(
            &dir,
            "fasttest.toml",
            "[run]\nsidecar = \"/tmp/fasttest-trim\"\n",
        );
        let e = load(&dir, &CliOverrides::default(), &[])
            .err()
            .unwrap_or_else(|| panic!("repo sidecar key must be rejected"));
        assert_eq!(e.code, "config_untrusted");

        // Trusted (user-global) layer: applies.
        let doc: toml::Value = "[run]\nsidecar = \"/tmp/fasttest-trim\"\n"
            .parse::<toml::Table>()
            .map(toml::Value::Table)
            .unwrap_or_else(|e| panic!("parse: {e}"));
        let mut cfg = Config::default();
        apply_file(&mut cfg, &doc, true).unwrap_or_else(|e| panic!("apply: {e}"));
        assert_eq!(cfg.sidecar, Some(PathBuf::from("/tmp/fasttest-trim")));
        // CLI override beats the file layer.
        let mut cfg2 = Config::default();
        apply_file(&mut cfg2, &doc, true).unwrap_or_else(|e| panic!("apply: {e}"));
        apply_cli(
            &mut cfg2,
            &CliOverrides {
                sidecar: Some(PathBuf::from("/tmp/other-trim")),
                ..CliOverrides::default()
            },
        );
        assert_eq!(cfg2.sidecar, Some(PathBuf::from("/tmp/other-trim")));
    }

    #[test]
    fn env_never_creates_suites() {
        let dir = tmpdir("envsuite");
        write(&dir, "fasttest.toml", "[project]\n");
        let env = vec![(
            "FASTTEST_SUITES_UNIT_ARGV".to_owned(),
            "cargo,test".to_owned(),
        )];
        assert!(load(&dir, &CliOverrides::default(), &env).is_err());
        write(
            &dir,
            "fasttest.toml",
            "[suites.unit]\nargv = [\"cargo\", \"test\"]\n",
        );
        let cfg =
            load(&dir, &CliOverrides::default(), &env).unwrap_or_else(|e| panic!("load: {e}"));
        assert_eq!(
            cfg.suites.get("unit").cloned(),
            Some(vec!["cargo".to_owned(), "test".to_owned()])
        );
    }

    #[test]
    fn root_discovery_walks_up() {
        let dir = tmpdir("root");
        write(&dir, "Cargo.toml", "[package]\nname = \"x\"\n");
        let nested = dir.join("a/b/c");
        std::fs::create_dir_all(&nested).unwrap_or_else(|e| panic!("mkdir: {e}"));
        let found = discover_root(&nested, None).unwrap_or_else(|e| panic!("discover: {e}"));
        assert_eq!(found, dir);
        assert!(discover_root(&dir, Some(&dir.join("missing"))).is_err());
    }

    #[test]
    fn trust_roundtrip_and_tamper() {
        let dir = tmpdir("trust");
        let state = dir.join("state");
        std::fs::create_dir_all(&state).unwrap_or_else(|e| panic!("mkdir: {e}"));
        let cfg_path = dir.join("fasttest.toml");
        write(&dir, "fasttest.toml", "[run]\ntimeout = \"1m\"\n");
        assert_eq!(trust_status(&state, &cfg_path), TrustStatus::Untrusted);
        record_trust(&state, &cfg_path).unwrap_or_else(|e| panic!("record: {e}"));
        assert_eq!(trust_status(&state, &cfg_path), TrustStatus::Trusted);
        write(&dir, "fasttest.toml", "[run]\ntimeout = \"2m\"\n");
        assert_eq!(trust_status(&state, &cfg_path), TrustStatus::Untrusted);
        record_trust(&state, &cfg_path).unwrap_or_else(|e| panic!("record: {e}"));
        revoke_trust(&state);
        assert_eq!(trust_status(&state, &cfg_path), TrustStatus::Untrusted);
    }
}
