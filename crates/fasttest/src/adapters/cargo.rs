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
        // Every failing test binary in one run: plain `cargo test`
        // stops at the first, hiding the other bugs (ADR-030).
        if d.subcommand == "test" && !argv.iter().any(|a| a == "--no-fail-fast") {
            argv.push(os("--no-fail-fast"));
        }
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
        let mut s = plan_cargo_rerun(&["cargo", "test"], base, ids, true)?;
        s.merge_streams = true;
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

/// Shared rerun planner for `cargo test` and `igl test`.
///
/// Cargo cannot combine `--doc` and unit/integration `--exact` filters in one
/// invocation, so when a run fails both unit/integration tests and doctests,
/// rerun the non-doctest failures with `--lib --tests` (which skips doctests);
/// `fasttest rerun` exits 7 (`unverified pass`) and requires a full `fasttest run`
/// afterward, so doctests are still verified before green.
pub(crate) fn plan_cargo_rerun(
    prefix: &[&str],
    base: &CommandSpec,
    ids: &[TestId],
    include_pkg: bool,
) -> Result<CommandSpec, PlanError> {
    if ids.is_empty() {
        return Err(PlanError::Message("no ids to rerun".to_owned()));
    }
    let non_doctest: Vec<&TestId> = ids.iter().filter(|id| !is_doctest_id(id)).collect();
    let all_doctest = non_doctest.is_empty();
    let mixed = !all_doctest && non_doctest.len() < ids.len();
    let selected: Vec<&TestId> = if mixed {
        non_doctest
    } else {
        ids.iter().collect()
    };
    for id in &selected {
        // Names travel after `-- --exact`, but a leading-dash name
        // is still rejected: libtest would parse it as a flag
        // before filters in some positions (T11).
        validate_rerun_segment(&id.name, false)?;
    }
    let mut argv: Vec<OsString> = prefix.iter().map(|s| os(s)).collect();
    if all_doctest {
        argv.push(os("--doc"));
    } else if mixed {
        argv.push(os("--lib"));
        argv.push(os("--tests"));
    }
    argv.push(os("--message-format=json"));
    let owned: Vec<TestId> = selected.iter().map(|id| (*id).clone()).collect();
    if include_pkg
        && !all_doctest
        && let Some(krate) = common_crate(&owned)
    {
        argv.push(os("-p"));
        argv.push(os(&krate));
    }
    argv.push(os("--"));
    argv.push(os("--exact"));
    for id in selected {
        argv.push(os(&libtest_name(id)));
    }
    let mut s = base.clone();
    s.argv = argv;
    s.artifacts.clear();
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn mixed_unit_and_doctest_rerun_targets_non_doctests() {
        let base = CommandSpec::new(vec![os("cargo"), os("test")], PathBuf::from("/tmp"));
        let ids = vec![
            TestId {
                ecosystem: fasttest_core::Ecosystem::Rust,
                file: "tests/test.rs".into(),
                suite: vec!["serde_json".into()],
                name: "tests::test_eq".into(),
                params: String::new(),
            },
            TestId {
                ecosystem: fasttest_core::Ecosystem::Rust,
                file: "src/lib.rs".into(),
                suite: vec!["serde_json".into()],
                name: "src/lib.rs - foo (line 10)".into(),
                params: String::new(),
            },
        ];
        let args: Vec<String> = CargoAdapter
            .rerun(&base, &ids, Path::new("/tmp"))
            .map(|spec| {
                spec.argv
                    .iter()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        assert!(args.contains(&"--lib".to_owned()), "{args:?}");
        assert!(args.contains(&"--tests".to_owned()), "{args:?}");
        assert!(!args.contains(&"--doc".to_owned()), "{args:?}");
        assert!(args.contains(&"tests::test_eq".to_owned()), "{args:?}");
        assert!(!args.iter().any(|a| a.contains("(line 10)")), "{args:?}");
    }
}
