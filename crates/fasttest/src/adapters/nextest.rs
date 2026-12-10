//! nextest adapter: JUnit via a generated `--tool-config-file`
//! added to the *active* profile (never forces `--profile`,
//! ADR-021). Doctests are not run by nextest; `verify` adds a
//! `cargo test --doc` phase via [`NextestAdapter::doctest_command`].

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use fasttest_core::{Framework, InvocationKind, Parser, TestId};
use fasttest_exec::{ArtifactSpec, CommandSpec};

use crate::adapters::{
    Adapter, Detection, DetectionKind, FlagRule, ManifestSnapshot, PlanError, PlanReq, flag,
    flag_value, has_flag, is_doctest_id, os, program_name, spec, validate_rerun_segment,
    wrapper_token_index,
};

/// The active nextest profile for injection: user's `--profile`/
/// `-P`, else `NEXTEST_PROFILE`, else `default`. fasttest never
/// injects `--profile` itself.
pub fn active_profile(args: &[OsString]) -> String {
    if let Some(p) = flag_value(args, "--profile", "-P")
        && !p.is_empty()
    {
        return p;
    }
    match std::env::var("NEXTEST_PROFILE") {
        Ok(p) if !p.is_empty() => p,
        _ => "default".to_owned(),
    }
}

/// TOML-basic-string escape for embedding a path in generated config.
fn toml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Write the generated tool-config: JUnit on the active profile,
/// output into the run dir (never the repo). Returns (config, junit).
pub fn write_tool_config(run_dir: &Path, profile: &str) -> Result<(PathBuf, PathBuf), PlanError> {
    if profile.is_empty()
        || !profile
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(PlanError::Message(format!(
            "invalid nextest profile name {profile:?}"
        )));
    }
    std::fs::create_dir_all(run_dir)?;
    let junit = run_dir.join("junit.xml");
    let config = run_dir.join("nextest-tool-config.toml");
    let body = format!(
        "[profile.{}.junit]\npath = \"{}\"\n",
        profile,
        toml_escape(&junit.to_string_lossy())
    );
    std::fs::write(&config, body)?;
    Ok((config, junit))
}

/// Validate a nextest rerun id segment for `-E 'test(=…)'` filter
/// expressions: no whitespace, filter metacharacters, or quotes
/// (T11 — ids are argv elements, but filter syntax is a second
/// injection surface inside the single argv element).
fn validate_filter_segment(name: &str) -> Result<(), PlanError> {
    validate_rerun_segment(name, false)?;
    if name
        .chars()
        .any(|c| c.is_whitespace() || "()|&!\"'\\".contains(c))
    {
        return Err(PlanError::RejectedId(name.to_owned()));
    }
    Ok(())
}

/// `cargo nextest run` adapter.
#[derive(Debug, Default)]
pub struct NextestAdapter;

impl NextestAdapter {
    /// The `verify` doctest phase: `cargo test --doc` with JSON
    /// messages, merged streams (cargo parser native path).
    pub fn doctest_command(
        &self,
        root: &Path,
        timeout: std::time::Duration,
        max_raw: u64,
    ) -> CommandSpec {
        let req = PlanReq {
            root: root.to_path_buf(),
            user_args: Vec::new(),
            timeout,
            max_raw_bytes: max_raw,
            selector_args: Vec::new(),
        };
        let mut s = spec(
            vec![
                os("cargo"),
                os("test"),
                os("--doc"),
                os("--message-format=json"),
            ],
            &req,
        );
        s.merge_streams = true;
        s
    }
}

impl Adapter for NextestAdapter {
    fn framework(&self) -> Framework {
        Framework::Nextest
    }

    fn detect(&self, argv: &[OsString], _m: &ManifestSnapshot) -> Option<Detection> {
        if argv.is_empty() {
            return None;
        }
        let prog = program_name(&argv[0]);
        let a1 = argv.get(1).map(|a| a.to_string_lossy().into_owned());
        let a2 = argv.get(2).map(|a| a.to_string_lossy().into_owned());
        let exact = |args_from: usize, prefix: Vec<OsString>| Detection {
            kind: DetectionKind::Exact,
            framework: Framework::Nextest,
            invocation: InvocationKind::Test,
            subcommand: "run".to_owned(),
            args_from,
            prefix,
        };
        if prog == "cargo" && a1.as_deref() == Some("nextest") {
            return Some(exact(
                if a2.as_deref() == Some("run") { 3 } else { 2 },
                vec![argv[0].clone(), argv[1].clone()],
            ));
        }
        if (prog == "nextest" || prog == "cargo-nextest")
            && (a1.as_deref() == Some("run") || a1.is_none())
        {
            return Some(exact(
                if a1.as_deref() == Some("run") { 2 } else { 1 },
                vec![argv[0].clone()],
            ));
        }
        if wrapper_token_index(argv, "nextest").is_some() {
            return Some(Detection {
                kind: DetectionKind::Wrapper,
                framework: Framework::Nextest,
                invocation: InvocationKind::Test,
                subcommand: "run".to_owned(),
                args_from: argv.len(),
                prefix: argv.to_vec(),
            });
        }
        None
    }

    fn plan(&self, d: &Detection, req: &PlanReq, run_dir: &Path) -> Result<CommandSpec, PlanError> {
        if d.kind == DetectionKind::Wrapper {
            return Err(PlanError::Message(
                "wrapper invocations are planned by the caller without injection".to_owned(),
            ));
        }
        let mut argv: Vec<OsString> = vec![os("cargo"), os("nextest"), os("run")];
        let mut artifacts = Vec::new();
        if !has_flag(&req.user_args, "--tool-config-file") {
            let profile = active_profile(&req.user_args);
            let (config, junit) = write_tool_config(run_dir, &profile)?;
            argv.push(os("--tool-config-file"));
            argv.push(os(&format!("fasttest:{}", config.to_string_lossy())));
            artifacts.push(ArtifactSpec {
                source: junit,
                name: "junit.xml".to_owned(),
            });
        }
        // ADR-009 graph-tier selection (`-p <pkg>` pairs).
        argv.extend(req.selector_args.iter().cloned());
        argv.extend(req.user_args.iter().cloned());
        let mut s = spec(argv, req);
        s.artifacts = artifacts;
        Ok(s)
    }

    fn rerun(
        &self,
        base: &CommandSpec,
        ids: &[TestId],
        run_dir: &Path,
    ) -> Result<CommandSpec, PlanError> {
        if ids.is_empty() {
            return Err(PlanError::Message("no ids to rerun".to_owned()));
        }
        for id in ids {
            if is_doctest_id(id) {
                return Err(PlanError::RejectedId(format!(
                    "doctest id is not runnable by nextest: {}",
                    id.name
                )));
            }
            validate_filter_segment(&id.name)?;
        }
        // Rebuild argv: keep cargo/nextest/run + tool-config, drop
        // user filters, append exact filter expression. A fasttest-
        // generated tool-config embeds the *parent* run dir (JUnit
        // path), so regenerate it for this run dir and repoint the
        // collected artifact; a user-supplied config passes through.
        let mut argv: Vec<OsString> = vec![os("cargo"), os("nextest"), os("run")];
        let mut artifacts = base.artifacts.clone();
        let mut i = 0usize;
        while i < base.argv.len() {
            let s = base.argv[i].to_string_lossy();
            if s == "--tool-config-file" {
                if let Some(v) = base.argv.get(i + 1) {
                    if v.to_string_lossy().starts_with("fasttest:") {
                        let profile = active_profile(&base.argv);
                        let (config, junit) = write_tool_config(run_dir, &profile)?;
                        argv.push(os("--tool-config-file"));
                        argv.push(os(&format!("fasttest:{}", config.to_string_lossy())));
                        artifacts = vec![ArtifactSpec {
                            source: junit,
                            name: "junit.xml".to_owned(),
                        }];
                    } else {
                        argv.push(base.argv[i].clone());
                        argv.push(v.clone());
                    }
                }
                i += 2;
                continue;
            }
            if let Some(v) = s.strip_prefix("--tool-config-file=") {
                if v.starts_with("fasttest:") {
                    let profile = active_profile(&base.argv);
                    let (config, junit) = write_tool_config(run_dir, &profile)?;
                    argv.push(os(&format!(
                        "--tool-config-file=fasttest:{}",
                        config.to_string_lossy()
                    )));
                    artifacts = vec![ArtifactSpec {
                        source: junit,
                        name: "junit.xml".to_owned(),
                    }];
                } else {
                    argv.push(os(&format!("--tool-config-file={v}")));
                }
            }
            i += 1;
        }
        let expr = ids
            .iter()
            .map(|id| format!("test(={})", id.name))
            .collect::<Vec<_>>()
            .join(" | ");
        argv.push(os("-E"));
        argv.push(os(&expr));
        let mut s = base.clone();
        s.argv = argv;
        s.artifacts = artifacts;
        Ok(s)
    }

    fn allowed_flags(&self) -> &'static [FlagRule] {
        static FLAGS: &[FlagRule] = &[
            flag("--package", true),
            flag("-p", true),
            flag("--workspace", false),
            flag("--profile", true),
            flag("-P", true),
            flag("--no-fail-fast", false),
            flag("--retries", true),
            flag("--test-threads", true),
            flag("--no-tests", true),
            flag("--run-ignored", true),
            flag("--exact", true),
            flag("--offline", false),
            flag("--frozen", false),
            flag("--locked", false),
            flag("--exclude", true),
        ];
        FLAGS
    }

    fn output_flags(&self) -> &'static [&'static str] {
        &["--tool-config-file"]
    }

    fn parser(&self) -> &'static dyn Parser {
        static PARSER: fasttest_core::adapters::nextest::NextestParser =
            fasttest_core::adapters::nextest::NextestParser;
        &PARSER
    }
}

/// Whether any target in `root` has doctests (`cargo metadata`
/// `target.doctest`). Used to set `ctx.doctest_capable` for the
/// nextest doctest-gap rule (VAL-ADAPT1-002). Best-effort: false on
/// any failure (metadata is advisory here).
pub fn target_has_doctests(root: &Path) -> bool {
    let out = std::process::Command::new("cargo")
        .args(["metadata", "--format-version=1", "--no-deps"])
        .current_dir(root)
        .output();
    let Ok(out) = out else { return false };
    if !out.status.success() {
        return false;
    }
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(&out.stdout) else {
        return false;
    };
    let Some(packages) = v.get("packages").and_then(|p| p.as_array()) else {
        return false;
    };
    packages.iter().any(|pkg| {
        pkg.get("targets")
            .and_then(|t| t.as_array())
            .is_some_and(|targets| {
                targets.iter().any(|t| {
                    t.get("doctest").and_then(serde_json::Value::as_bool) == Some(true)
                        && t.get("test").and_then(serde_json::Value::as_bool) == Some(true)
                })
            })
    })
}
