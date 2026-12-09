//! Cargo adapter (Tier 1, merged streams for `cargo test`).

use std::ffi::OsString;
use std::path::Path;

use fasttest_core::{Framework, InvocationKind, Parser, TestId};
use fasttest_exec::CommandSpec;

use crate::adapters::{
    Adapter, Detection, DetectionKind, FlagRule, ManifestSnapshot, PlanError, PlanReq,
    common_crate, flag, has_flag, is_doctest_id, libtest_name, os, program_name, spec,
    validate_rerun_segment, wrapper_token_index,
};

const SUBCOMMANDS: [&str; 4] = ["test", "build", "check", "clippy"];

fn invocation_of(sub: &str) -> InvocationKind {
    match sub {
        "test" => InvocationKind::Test,
        "clippy" => InvocationKind::Lint,
        _ => InvocationKind::Build,
    }
}

/// `cargo test|build|check|clippy` adapter.
#[derive(Debug, Default)]
pub struct CargoAdapter;

impl Adapter for CargoAdapter {
    fn framework(&self) -> Framework {
        Framework::Cargo
    }

    fn detect(&self, argv: &[OsString], _m: &ManifestSnapshot) -> Option<Detection> {
        if argv.is_empty() {
            return None;
        }
        let prog = program_name(&argv[0]);
        let arg1 = argv.get(1).map(|a| a.to_string_lossy().into_owned());
        if prog == "cargo" {
            if let Some(sub) = arg1
                && SUBCOMMANDS.contains(&sub.as_str())
            {
                return Some(Detection {
                    kind: DetectionKind::Exact,
                    framework: Framework::Cargo,
                    invocation: invocation_of(&sub),
                    subcommand: sub,
                    args_from: 2,
                    prefix: vec![argv[0].clone()],
                });
            }
            return None;
        }
        // Wrapper: `make test` style invocations mentioning cargo.
        if let Some(_idx) = wrapper_token_index(argv, "cargo") {
            return Some(Detection {
                kind: DetectionKind::Wrapper,
                framework: Framework::Cargo,
                invocation: InvocationKind::Test,
                subcommand: "test".to_owned(),
                args_from: argv.len(),
                prefix: argv.to_vec(),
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
            // Tier 3: never rewrite a wrapper's argv (ADR-005).
            return Err(PlanError::Message(
                "wrapper invocations are planned by the caller without injection".to_owned(),
            ));
        }
        let mut argv: Vec<OsString> = vec![os("cargo"), os(&d.subcommand)];
        if !has_flag(&req.user_args, "--message-format") {
            argv.push(os("--message-format=json"));
        }
        // ADR-009 graph-tier selection (`-p <pkg>` pairs).
        argv.extend(req.selector_args.iter().cloned());
        argv.extend(req.user_args.iter().cloned());
        let mut s = spec(argv, req);
        // cargo test: merged streams keep crate attribution (ADR-021).
        s.merge_streams = d.subcommand == "test";
        Ok(s)
    }

    fn rerun(
        &self,
        base: &CommandSpec,
        ids: &[TestId],
        _run_dir: &Path,
    ) -> Result<CommandSpec, PlanError> {
        if ids.is_empty() {
            return Err(PlanError::Message("no ids to rerun".to_owned()));
        }
        let any_doctest = ids.iter().any(is_doctest_id);
        let all_doctest = ids.iter().all(is_doctest_id);
        if any_doctest && !all_doctest {
            return Err(PlanError::RejectedId(
                "mixed unit and doctest ids cannot rerun in one invocation".to_owned(),
            ));
        }
        for id in ids {
            // Names travel after `-- --exact`, but a leading-dash name
            // is still rejected: libtest would parse it as a flag
            // before filters in some positions (T11).
            validate_rerun_segment(&id.name, false)?;
        }
        let mut argv: Vec<OsString> = vec![os("cargo"), os("test")];
        if all_doctest {
            argv.push(os("--doc"));
        }
        argv.push(os("--message-format=json"));
        if let Some(krate) = common_crate(ids)
            && !all_doctest
        {
            argv.push(os("-p"));
            argv.push(os(&krate));
        }
        argv.push(os("--"));
        argv.push(os("--exact"));
        for id in ids {
            argv.push(os(&libtest_name(id)));
        }
        let mut s = base.clone();
        s.argv = argv;
        s.merge_streams = true;
        s.artifacts.clear();
        Ok(s)
    }

    fn allowed_flags(&self) -> &'static [FlagRule] {
        static FLAGS: &[FlagRule] = &[
            flag("--package", true),
            flag("-p", true),
            flag("--lib", false),
            flag("--bins", false),
            flag("--tests", false),
            flag("--doc", false),
            flag("--no-doc", false),
            flag("--no-fail-fast", false),
            flag("--workspace", false),
            flag("--features", true),
            flag("-F", true),
            flag("--all-features", false),
            flag("--no-default-features", false),
            flag("--release", false),
            flag("--target", true),
            flag("--jobs", true),
            flag("-j", true),
            flag("--offline", false),
            flag("--frozen", false),
            flag("--locked", false),
            flag("--exclude", true),
        ];
        FLAGS
    }

    fn output_flags(&self) -> &'static [&'static str] {
        &["--message-format"]
    }

    fn parser(&self) -> &'static dyn Parser {
        static PARSER: fasttest_core::adapters::cargo::CargoParser =
            fasttest_core::adapters::cargo::CargoParser;
        &PARSER
    }
}
