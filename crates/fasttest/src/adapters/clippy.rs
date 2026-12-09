//! Clippy adapter (Tier-2, VAL-ADAPT2-001): `cargo clippy
//! --message-format=json` (the cargo adapter's Lint subcommand
//! under its own `--runner clippy` name). Collision: a user
//! `--message-format` wins (the cargo parser's human/`--pretty`
//! text fallback then applies at `parsed` evidence).

use std::ffi::OsString;
use std::path::Path;

use fasttest_core::{Framework, InvocationKind, Parser, TestId};
use fasttest_exec::CommandSpec;

use crate::adapters::{
    Adapter, Detection, DetectionKind, FlagRule, ManifestSnapshot, PlanError, PlanReq,
    common_crate, flag, has_flag, os, program_name, spec,
};

/// Cargo-level flags that belong before the `--` separator
/// (value-taking ones consume the next argv token in the
/// caller-visible shape; `--flag=value` forms are self-contained).
fn is_cargo_clippy_flag(text: &str) -> bool {
    const FLAGS: &[&str] = &[
        "--all-targets",
        "--all-features",
        "--no-default-features",
        "--features",
        "-p",
        "--package",
        "--lib",
        "--bins",
        "--tests",
        "--benches",
        "--target",
        "--manifest-path",
        "-j",
        "--jobs",
        "--locked",
        "--frozen",
        "--offline",
        "-q",
        "--quiet",
        "--color",
        "--message-format",
        "--release",
        "--profile",
        "--workspace",
        "--all",
        "-r",
    ];
    FLAGS.contains(&text) || FLAGS.iter().any(|f| text.starts_with(&format!("{f}=")))
}

/// The clippy adapter.
#[derive(Debug, Default)]
pub struct ClippyAdapter;

impl Adapter for ClippyAdapter {
    fn framework(&self) -> Framework {
        Framework::Clippy
    }

    fn detect(&self, argv: &[OsString], _m: &ManifestSnapshot) -> Option<Detection> {
        if argv.is_empty() {
            return None;
        }
        let prog = program_name(&argv[0]);
        let a1 = argv.get(1).map(|a| a.to_string_lossy().into_owned());
        if prog == "cargo" && a1.as_deref() == Some("clippy") {
            return Some(Detection {
                kind: DetectionKind::Exact,
                framework: Framework::Clippy,
                invocation: InvocationKind::Lint,
                subcommand: "clippy".to_owned(),
                args_from: 2,
                prefix: vec![argv[0].clone(), argv[1].clone()],
            });
        }
        None
    }

    fn plan(
        &self,
        d: &Detection,
        req: &PlanReq,
        _run_dir: &Path,
    ) -> Result<CommandSpec, PlanError> {
        if d.kind == DetectionKind::Wrapper {
            return Err(PlanError::Message(
                "wrapper invocations are planned by the caller without injection".to_owned(),
            ));
        }
        let mut argv: Vec<OsString> = vec![os("cargo"), os("clippy")];
        if !has_flag(&req.user_args, "--message-format") {
            argv.push(os("--message-format=json"));
        }
        argv.extend(req.selector_args.iter().cloned());
        // The CLI strips the user's `--` separator; rustc/clippy
        // flags (`-D warnings`, `-A clippy::all`, ...) must go
        // back after one. Cargo-level flags stay before it.
        let mut seen_sep = false;
        let mut i = 0;
        while i < req.user_args.len() {
            let arg = &req.user_args[i];
            let text = arg.to_string_lossy();
            if text == "--" {
                seen_sep = true;
                i += 1;
                continue;
            }
            if !seen_sep && !is_cargo_clippy_flag(&text) {
                argv.push(os("--"));
                seen_sep = true;
            }
            argv.push(arg.clone());
            i += 1;
            // Value-taking cargo flags consume the next token
            // (`--features foo`, `-p foo`); `--flag=value` does not.
            const VALUE_FLAGS: &[&str] = &[
                "--features",
                "-p",
                "--package",
                "--target",
                "--manifest-path",
                "-j",
                "--jobs",
                "--color",
                "--message-format",
                "--profile",
            ];
            if !seen_sep
                && VALUE_FLAGS.contains(&text.as_ref())
                && i < req.user_args.len()
                && req.user_args[i].to_string_lossy() != "--"
            {
                argv.push(req.user_args[i].clone());
                i += 1;
            }
        }
        let mut s = spec(argv, req);
        s.merge_streams = true;
        Ok(s)
    }

    fn rerun(
        &self,
        base: &CommandSpec,
        ids: &[TestId],
        _run_dir: &Path,
    ) -> Result<CommandSpec, PlanError> {
        // Clippy diagnostics are whole-crate: rerun clippy for
        // the stored crate(s) (ids carry the crate in suite[0]
        // when present), never a test filter.
        let mut argv: Vec<OsString> = vec![os("cargo"), os("clippy"), os("--message-format=json")];
        if let Some(krate) = common_crate(ids) {
            if krate.starts_with('-') || krate.contains(|c: char| c.is_whitespace()) {
                return Err(PlanError::RejectedId(krate));
            }
            argv.push(os("-p"));
            argv.push(os(&krate));
        }
        let mut s = base.clone();
        s.argv = argv;
        s.artifacts.clear();
        s.artifact_globs.clear();
        Ok(s)
    }

    fn allowed_flags(&self) -> &'static [FlagRule] {
        static FLAGS: &[FlagRule] = &[
            flag("--all-targets", false),
            flag("--all-features", false),
            flag("--no-default-features", false),
            flag("--features", true),
            flag("-p", true),
            flag("--package", true),
            flag("--lib", false),
            flag("--bins", false),
            flag("--tests", false),
        ];
        FLAGS
    }

    fn output_flags(&self) -> &'static [&'static str] {
        &["--message-format"]
    }

    fn parser(&self) -> &'static dyn Parser {
        static PARSER: fasttest_core::adapters::clippy::ClippyParser =
            fasttest_core::adapters::clippy::ClippyParser;
        &PARSER
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::ManifestSnapshot;

    #[test]
    fn plan_injects_message_format() {
        let m = ManifestSnapshot {
            root: std::path::PathBuf::from("."),
        };
        let d = ClippyAdapter
            .detect(&[os("cargo"), os("clippy")], &m)
            .unwrap_or_else(|| panic!("detect"));
        let req = crate::adapters::test_req(&[]).0;
        let s = ClippyAdapter
            .plan(&d, &req, &req.root)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        let strs: Vec<String> = s
            .argv
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            strs,
            ["cargo", "clippy", "--message-format=json"],
            "{strs:?}"
        );
        assert!(s.merge_streams);
    }
}
