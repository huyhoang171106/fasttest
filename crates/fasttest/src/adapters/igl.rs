//! igl adapter: `--message-format=json` preferred (incl.
//! `test-suite-finished`); the parser's fallback order is igl JSON
//! -> nextest JUnit -> libtest text (ADR-021, VAL-ADAPT1-003).

use std::ffi::OsString;
use std::path::Path;

use fasttest_core::{Framework, InvocationKind, Parser, TestId};
use fasttest_exec::CommandSpec;

use crate::adapters::{
    Adapter, Detection, DetectionKind, FlagRule, ManifestSnapshot, PlanError, PlanReq, flag,
    has_flag, is_doctest_id, libtest_name, os, program_name, spec, validate_rerun_segment,
    wrapper_token_index,
};

const SUBCOMMANDS: [&str; 4] = ["test", "build", "check", "clippy"];

fn invocation_of(sub: &str) -> InvocationKind {
    match sub {
        "test" => InvocationKind::Test,
        "clippy" => InvocationKind::Lint,
        _ => InvocationKind::Build,
    }
}

/// `igl test|build|check|clippy` adapter.
#[derive(Debug, Default)]
pub struct IglAdapter;

impl Adapter for IglAdapter {
    fn framework(&self) -> Framework {
        Framework::Igl
    }

    fn detect(&self, argv: &[OsString], _m: &ManifestSnapshot) -> Option<Detection> {
        if argv.is_empty() {
            return None;
        }
        let prog = program_name(&argv[0]);
        let sub = argv.get(1).map(|a| a.to_string_lossy().into_owned());
        if prog == "igl" {
            if let Some(sub) = sub
                && SUBCOMMANDS.contains(&sub.as_str())
            {
                return Some(Detection {
                    kind: DetectionKind::Exact,
                    framework: Framework::Igl,
                    invocation: invocation_of(&sub),
                    subcommand: sub,
                    args_from: 2,
                    prefix: vec![argv[0].clone()],
                });
            }
            return None;
        }
        if wrapper_token_index(argv, "igl").is_some() {
            return Some(Detection {
                kind: DetectionKind::Wrapper,
                framework: Framework::Igl,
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
            return Err(PlanError::Message(
                "wrapper invocations are planned by the caller without injection".to_owned(),
            ));
        }
        let mut argv: Vec<OsString> = vec![os("igl"), os(&d.subcommand)];
        if !has_flag(&req.user_args, "--message-format") {
            argv.push(os("--message-format=json"));
        }
        // ADR-009 graph-tier selection (`-p <pkg>` pairs).
        argv.extend(req.selector_args.iter().cloned());
        argv.extend(req.user_args.iter().cloned());
        Ok(spec(argv, req))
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
            validate_rerun_segment(&id.name, false)?;
        }
        let mut argv: Vec<OsString> = vec![os("igl"), os("test")];
        if all_doctest {
            argv.push(os("--doc"));
        }
        argv.push(os("--message-format=json"));
        argv.push(os("--"));
        argv.push(os("--exact"));
        for id in ids {
            argv.push(os(&libtest_name(id)));
        }
        let mut s = base.clone();
        s.argv = argv;
        s.artifacts.clear();
        Ok(s)
    }

    fn allowed_flags(&self) -> &'static [FlagRule] {
        static FLAGS: &[FlagRule] = &[
            flag("--package", true),
            flag("-p", true),
            flag("--workspace", false),
            flag("--exclude", true),
            flag("--doc", false),
            flag("--no-doc", false),
            flag("--no-fail-fast", false),
            flag("--features", true),
            flag("-F", true),
            flag("--all-features", false),
            flag("--no-default-features", false),
            flag("--offline", false),
            flag("--jobs", true),
        ];
        FLAGS
    }

    fn output_flags(&self) -> &'static [&'static str] {
        &["--message-format"]
    }

    fn parser(&self) -> &'static dyn Parser {
        static PARSER: fasttest_core::adapters::igl::IglParser =
            fasttest_core::adapters::igl::IglParser;
        &PARSER
    }
}
