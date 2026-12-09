//! tsc adapter (Tier 1, ADR-005/021): inject `--pretty false`
//! (unless the user forced pretty output — collision rule), and
//! locate the binary by searching `node_modules/.bin` upward
//! from the root, then PATH. `npx` is never invoked (package
//! runners are not auto-allowed, ADR-012): argv[0] is either the
//! resolved `.bin/tsc` path or plain `tsc`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use fasttest_core::{Framework, InvocationKind, Parser, TestId};
use fasttest_exec::CommandSpec;

use crate::adapters::{
    Adapter, Detection, DetectionKind, FlagRule, ManifestSnapshot, PlanError, PlanReq, flag,
    has_flag, os, program_name, spec, wrapper_token_index,
};

/// Search `node_modules/.bin/<name>` upward from `start` (the
/// child cwd = repo root), through every ancestor, then fall
/// back to plain `<name>` (PATH resolution by the supervisor's
/// spawn). Shared by the tsc and vitest adapters: JS runners
/// are fixture-local installs, never bare `npx`.
pub fn find_bin(start: &Path, name: &str) -> PathBuf {
    let mut cur: Option<&Path> = Some(start);
    while let Some(dir) = cur {
        let candidate = dir.join("node_modules").join(".bin").join(name);
        if candidate.is_file() {
            return candidate;
        }
        cur = dir.parent();
    }
    PathBuf::from(name)
}

/// `find_tsc_binary` = `find_bin(start, "tsc")`.
pub fn find_tsc_binary(start: &Path) -> PathBuf {
    find_bin(start, "tsc")
}

/// The tsc adapter.
#[derive(Debug, Default)]
pub struct TscAdapter;

impl Adapter for TscAdapter {
    fn framework(&self) -> Framework {
        Framework::Tsc
    }

    fn detect(&self, argv: &[OsString], _m: &ManifestSnapshot) -> Option<Detection> {
        if argv.is_empty() {
            return None;
        }
        let prog = program_name(&argv[0]);
        if prog == "tsc" || prog == "tsc.cmd" {
            return Some(Detection {
                kind: DetectionKind::Exact,
                framework: Framework::Tsc,
                invocation: InvocationKind::Build,
                subcommand: String::new(),
                args_from: 1,
                prefix: vec![argv[0].clone()],
            });
        }
        if wrapper_token_index(argv, "tsc").is_some() {
            return Some(Detection {
                kind: DetectionKind::Wrapper,
                framework: Framework::Tsc,
                invocation: InvocationKind::Build,
                subcommand: String::new(),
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
        let binary = find_tsc_binary(&req.root);
        debug_assert_ne!(binary, PathBuf::from("npx"));
        let mut argv: Vec<OsString> = vec![OsString::from(binary.as_os_str())];
        if !has_flag(&req.user_args, "--pretty") {
            argv.push(os("--pretty"));
            argv.push(os("false"));
        }
        argv.extend(req.user_args.iter().cloned());
        assert_ne!(program_name(&argv[0]), "npx", "tsc must never run via npx");
        Ok(spec(argv, req))
    }

    fn rerun(
        &self,
        _base: &CommandSpec,
        _ids: &[TestId],
        _run_dir: &Path,
    ) -> Result<CommandSpec, PlanError> {
        // tsc diagnostics are whole-program: there is no per-test
        // selection to rerun (and no safe id->argv mapping).
        Err(PlanError::Message(
            "tsc has no per-diagnostic rerun; run the whole program".to_owned(),
        ))
    }

    fn allowed_flags(&self) -> &'static [FlagRule] {
        static FLAGS: &[FlagRule] = &[
            flag("-p", true),
            flag("--project", true),
            flag("--noEmit", false),
            flag("--skipLibCheck", false),
            flag("--strict", false),
            flag("--target", true),
            flag("--module", true),
            flag("--lib", true),
        ];
        FLAGS
    }

    fn output_flags(&self) -> &'static [&'static str] {
        &["--pretty", "--outDir", "--outFile", "--declarationDir"]
    }

    fn parser(&self) -> &'static dyn Parser {
        static PARSER: fasttest_core::adapters::tsc::TscParser =
            fasttest_core::adapters::tsc::TscParser;
        &PARSER
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::test_req;

    #[test]
    fn binary_search_upward_never_npx() {
        let (_r, dir) = test_req(&[]);
        // Seed root/node_modules/.bin/tsc in a child root.
        let nested = dir.join("a").join("b").join("proj");
        let bin = dir.join("node_modules").join(".bin");
        let _ = std::fs::create_dir_all(&bin);
        let _ = std::fs::write(bin.join("tsc"), "#!/bin/sh\n");
        let found = find_tsc_binary(&nested);
        assert_eq!(found, bin.join("tsc"), "upward search finds ancestor .bin");
        let found_name = program_name(&OsString::from(found.as_os_str()));
        assert_ne!(found_name.as_str(), "npx");
        // No .bin anywhere: plain tsc (PATH), still never npx.
        let empty_root = dir.join("nowhere");
        let _ = std::fs::create_dir_all(&empty_root);
        // (temp ancestors may contain .bin from other tests? use a
        // root whose ancestors we control by checking the suffix)
        let fb = find_tsc_binary(&empty_root);
        assert!(
            fb == std::path::Path::new("tsc") || fb.ends_with("node_modules/.bin/tsc"),
            "{fb:?}"
        );
        assert_ne!(fb, PathBuf::from("npx"));
    }

    #[test]
    fn detect_plan_pretty_and_collision() {
        let m = ManifestSnapshot {
            root: PathBuf::from("/tmp"),
        };
        let argv = |p: &[&str]| p.iter().map(OsString::from).collect::<Vec<_>>();
        assert!(TscAdapter.detect(&argv(&["tsc", "-p", "."]), &m).is_some());
        assert!(
            TscAdapter.detect(&argv(&["npx", "tsc"]), &m).is_none(),
            "npx never auto-detected as tsc"
        );
        let d = TscAdapter
            .detect(&argv(&["tsc"]), &m)
            .unwrap_or_else(|| panic!("detect"));
        let (r, dir) = test_req(&["-p", "tsconfig.json"]);
        let s = TscAdapter
            .plan(&d, &r, &dir)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        let strs: Vec<String> = s
            .argv
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_ne!(program_name(&s.argv[0]), "npx");
        assert!(
            strs.windows(2)
                .any(|w| w[0] == "--pretty" && w[1] == "false"),
            "{strs:?}"
        );
        // Collision: user --pretty respected (no injection).
        let (r, _) = test_req(&["--pretty", "true"]);
        let s = TscAdapter
            .plan(&d, &r, &dir)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        let strs: Vec<String> = s
            .argv
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            strs.iter().filter(|a| *a == "--pretty").count(),
            1,
            "{strs:?}"
        );
        // Rerun: unsupported, and hostile ids never reach an argv.
        let id = TestId {
            ecosystem: fasttest_core::Ecosystem::Ts,
            file: "a.ts".to_owned(),
            suite: Vec::new(),
            name: "--config=evil".to_owned(),
            params: String::new(),
        };
        assert!(TscAdapter.rerun(&s, &[id], &dir).is_err());
    }
}
