//! vitest adapter (Tier 1, ADR-005/021): Exact `vitest` /
//! `vitest run` gets `--run` (bare `vitest` never enters watch
//! mode), `--reporter=default --reporter=json`, and
//! `--outputFile=<run_dir>/vitest.json` — without `--outputFile`
//! the JSON reporter writes `.vitest/json/output.json` into the
//! repo (verified live). User `--reporter`/`--outputFile` flags
//! are respected (collision rule); a user artifact outside the
//! root is not read (tier 3 text fallback).

use std::ffi::OsString;
use std::path::Path;

use fasttest_core::{Framework, InvocationKind, Parser, TestId};
use fasttest_exec::{ArtifactSpec, CommandSpec};

use crate::adapters::pytest::{is_inside_root, resolve_inside_root};
use crate::adapters::tsc::find_bin;
use crate::adapters::{
    Adapter, Detection, DetectionKind, FlagRule, ManifestSnapshot, PlanError, PlanReq, flag,
    flag_value, has_flag, os, program_name, spec, validate_rerun_segment, wrapper_token_index,
};

/// The vitest adapter.
#[derive(Debug, Default)]
pub struct VitestAdapter;

impl Adapter for VitestAdapter {
    fn framework(&self) -> Framework {
        Framework::Vitest
    }

    fn detect(&self, argv: &[OsString], _m: &ManifestSnapshot) -> Option<Detection> {
        if argv.is_empty() {
            return None;
        }
        let prog = program_name(&argv[0]);
        let a1 = argv.get(1).map(|a| a.to_string_lossy().into_owned());
        if prog == "vitest" {
            let args_from = if a1.as_deref() == Some("run") { 2 } else { 1 };
            return Some(Detection {
                kind: DetectionKind::Exact,
                framework: Framework::Vitest,
                invocation: InvocationKind::Test,
                subcommand: "run".to_owned(),
                args_from,
                prefix: vec![argv[0].clone()],
            });
        }
        if prog == "npx" && a1.as_deref() == Some("vitest") {
            let a2 = argv.get(2).map(|a| a.to_string_lossy().into_owned());
            let args_from = if a2.as_deref() == Some("run") { 3 } else { 2 };
            return Some(Detection {
                kind: DetectionKind::Exact,
                framework: Framework::Vitest,
                invocation: InvocationKind::Test,
                subcommand: "run".to_owned(),
                args_from,
                prefix: vec![argv[0].clone(), argv[1].clone()],
            });
        }
        if wrapper_token_index(argv, "vitest").is_some() {
            return Some(Detection {
                kind: DetectionKind::Wrapper,
                framework: Framework::Vitest,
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
        let json_run = run_dir.join("vitest.json");
        // Fixture-local install: resolve node_modules/.bin upward
        // (never bare `npx`), else plain `vitest` on PATH.
        let binary = find_bin(&req.root, "vitest");
        // ADR-009 native tier: `vitest related <changed files>`
        // runs exactly the dependent test files (live-verified on
        // vitest 5.1.2). Reporter/output injection below applies
        // unchanged in related mode.
        let related = !req.selector_args.is_empty();
        let mut argv: Vec<OsString> = vec![
            OsString::from(binary.as_os_str()),
            os(if related { "related" } else { "run" }),
        ];
        if related {
            argv.extend(req.selector_args.iter().cloned());
        }
        let mut artifacts: Vec<ArtifactSpec> = Vec::new();

        // Collision: user reporters/outputFile win.
        let user_reporter = has_flag(&req.user_args, "--reporter");
        let user_output = flag_value(&req.user_args, "--outputFile", "");
        if !user_reporter {
            argv.push(os("--reporter=default"));
        }
        if user_output.is_none() {
            if !user_reporter {
                argv.push(os("--reporter=json"));
            }
            argv.push(os(&format!("--outputFile={}", json_run.to_string_lossy())));
            artifacts.push(ArtifactSpec {
                source: json_run.clone(),
                name: "vitest.json".to_owned(),
            });
        } else if let Some(out) = &user_output {
            // Reuse only inside-root artifacts (T2).
            if is_inside_root(&req.root, Path::new(out)) {
                artifacts.push(ArtifactSpec {
                    source: resolve_inside_root(&req.root, Path::new(out)),
                    name: "vitest.json".to_owned(),
                });
            }
        }
        // Never watch: drop user --watch/-w tokens (we injected
        // `run`, which already forbids watch; belt and braces).
        let user_args: Vec<OsString> = req
            .user_args
            .iter()
            .filter(|a| {
                let s = a.to_string_lossy();
                s != "--watch" && s != "-w" && !s.starts_with("--watch=")
            })
            .cloned()
            .collect();
        argv.extend(user_args);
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
        let mut files: Vec<String> = Vec::new();
        let mut patterns: Vec<String> = Vec::new();
        for id in ids {
            if id.file.is_empty() {
                return Err(PlanError::RejectedId(
                    "vitest rerun needs the test file from the stored id".to_owned(),
                ));
            }
            validate_rerun_segment(&id.file, false)?;
            if id.file.contains('\n') {
                return Err(PlanError::RejectedId(id.file.clone()));
            }
            // vitest CLI: positional file filters + `-t` name
            // pattern (regex — escaped here, T11 second surface).
            // `-t` matches the full name; vitest 5 joins suites with
            // " > ", vitest 3 (and jest) with " " (live-verified), so
            // the pattern accepts either separator.
            let mut full = id.suite.join(" > ");
            if !full.is_empty() {
                full.push_str(" > ");
            }
            full.push_str(&id.name);
            if full.contains('\n') || full.contains('\r') {
                return Err(PlanError::RejectedId(full));
            }
            validate_rerun_segment(&full, false)?;
            if !files.contains(&id.file) {
                files.push(id.file.clone());
            }
            patterns.push(full_name_pattern(&id.suite, &id.name));
        }
        let binary = find_bin(&base.cwd, "vitest");
        let mut argv: Vec<OsString> = vec![
            OsString::from(binary.as_os_str()),
            os("run"),
            os("--reporter=default"),
            os("--reporter=json"),
            os(&format!(
                "--outputFile={}",
                run_dir.join("vitest.json").to_string_lossy()
            )),
        ];
        // `-t` must precede `--`: everything after the separator is
        // a positional file filter in vitest (the pattern would be
        // swallowed as a filename and every test in the file runs).
        if !patterns.is_empty() {
            argv.push(os("-t"));
            argv.push(os(&patterns.join("|")));
        }
        argv.push(os("--"));
        for f in &files {
            argv.push(os(f));
        }
        let mut s = base.clone();
        s.argv = argv;
        s.artifacts = vec![ArtifactSpec {
            source: run_dir.join("vitest.json"),
            name: "vitest.json".to_owned(),
        }];
        Ok(s)
    }

    fn allowed_flags(&self) -> &'static [FlagRule] {
        static FLAGS: &[FlagRule] = &[
            flag("-t", true),
            flag("--testNamePattern", true),
            flag("--testTimeout", true),
            flag("--hookTimeout", true),
            flag("--dir", true),
            flag("--project", true),
            flag("-u", false),
            flag("--update", false),
            flag("--pool", true),
            flag("--maxWorkers", true),
        ];
        FLAGS
    }

    fn output_flags(&self) -> &'static [&'static str] {
        &["--reporter", "--outputFile"]
    }

    fn parser(&self) -> &'static dyn Parser {
        static PARSER: fasttest_core::adapters::vitest::VitestParser =
            fasttest_core::adapters::vitest::VitestParser;
        &PARSER
    }
}

/// Escape regex metacharacters for a vitest `-t` pattern.
/// `-t` pattern for one test: escaped suite and name parts joined by
/// a separator group that matches both " > " and " ".
pub(crate) fn full_name_pattern(suite: &[String], name: &str) -> String {
    suite
        .iter()
        .map(String::as_str)
        .chain(std::iter::once(name))
        .map(regex_escape)
        .collect::<Vec<_>>()
        .join("(?: > | )")
}

pub(crate) fn regex_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if "()[]{}.*+?^$|\\".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::has_any_flag;
    use crate::adapters::test_req;

    fn tid(file: &str, suite: &[&str], name: &str) -> TestId {
        TestId {
            ecosystem: fasttest_core::Ecosystem::Js,
            file: file.to_owned(),
            suite: suite.iter().map(|s| (*s).to_owned()).collect(),
            name: name.to_owned(),
            params: String::new(),
        }
    }

    #[test]
    fn detect_plan_and_collision() {
        let m = ManifestSnapshot {
            root: std::path::PathBuf::from("/tmp"),
        };
        let argv = |p: &[&str]| p.iter().map(OsString::from).collect::<Vec<_>>();
        let d = VitestAdapter
            .detect(&argv(&["vitest"]), &m)
            .unwrap_or_else(|| panic!("bare"));
        assert_eq!(d.args_from, 1);
        let d = VitestAdapter
            .detect(&argv(&["vitest", "run", "tests/"]), &m)
            .unwrap_or_else(|| panic!("run"));
        assert_eq!(d.args_from, 2);
        let (r, dir) = test_req(&["tests/x.test.ts"]);
        let s = VitestAdapter
            .plan(&d, &r, &dir)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        let joined = s
            .argv
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(joined.contains("vitest run"), "{joined}");
        assert!(joined.contains("--reporter=default"), "{joined}");
        assert!(joined.contains("--reporter=json"), "{joined}");
        assert!(joined.contains("--outputFile="), "{joined}");
        assert!(!joined.contains("--watch"), "{joined}");
        assert_eq!(s.artifacts.len(), 1);
        assert!(
            s.artifacts[0].source.starts_with(&dir),
            "artifact in run dir"
        );
        // Collision: user outputFile inside root reused; outside dropped.
        let (r, _) = test_req(&["--outputFile=reports/v.json"]);
        let s = VitestAdapter
            .plan(&d, &r, &dir)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        assert_eq!(s.artifacts.len(), 1);
        assert!(
            !s.argv.iter().any(|a| a
                .to_string_lossy()
                .contains(&dir.to_string_lossy().into_owned())
                && a.to_string_lossy().contains("outputFile")
                && !a.to_string_lossy().contains("reports")),
            "must not inject run-dir outputFile over user's"
        );
        let (r, _) = test_req(&["--outputFile=../escape.json"]);
        let s = VitestAdapter
            .plan(&d, &r, &dir)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        assert!(
            s.artifacts.is_empty(),
            "outside-root outputFile dropped (tier 3)"
        );
        // Watch flags stripped.
        let (r, _) = test_req(&["--watch"]);
        let s = VitestAdapter
            .plan(&d, &r, &dir)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        assert!(!s.argv.iter().any(|a| a.to_string_lossy() == "--watch"));
        assert!(
            has_any_flag(&s.argv, &["--run"])
                || s.argv.iter().any(|a| a.to_string_lossy() == "run")
        );
    }

    #[test]
    fn rerun_escapes_pattern_and_rejects_hostile() {
        let (r, dir) = test_req(&[]);
        let m = ManifestSnapshot { root: dir.clone() };
        let d = VitestAdapter
            .detect(&[os("vitest")], &m)
            .unwrap_or_else(|| panic!("detect"));
        let base = VitestAdapter
            .plan(&d, &r, &dir)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        let s = VitestAdapter
            .rerun(
                &base,
                &[tid("tests/x.test.ts", &["math (suite)"], "adds 1+1?")],
                &dir,
            )
            .unwrap_or_else(|e| panic!("rerun: {e}"));
        let strs: Vec<String> = s
            .argv
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let dd = strs
            .iter()
            .position(|a| a == "--")
            .unwrap_or_else(|| panic!("-- present"));
        assert_eq!(strs[dd + 1], "tests/x.test.ts");
        // Suite/name joined so both " > " (vitest 5) and " " (vitest 3) match, and
        // `-t` placed before `--` (after `--` it is a filename).
        let t_pos = strs
            .iter()
            .position(|a| a == "-t")
            .unwrap_or_else(|| panic!("-t present"));
        assert!(t_pos < dd, "-t must precede --: {strs:?}");
        assert!(
            strs.iter()
                .any(|a| a.contains("math \\(suite\\)(?: > | )adds 1\\+1\\?")),
            "{strs:?}"
        );
        assert!(
            VitestAdapter
                .rerun(&base, &[tid("-x", &[], "y")], &dir)
                .is_err()
        );
        assert!(
            VitestAdapter
                .rerun(&base, &[tid("--config=evil", &[], "y")], &dir)
                .is_err()
        );
        assert!(
            VitestAdapter
                .rerun(&base, &[tid("", &[], "y")], &dir)
                .is_err()
        );
        assert!(VitestAdapter.rerun(&base, &[], &dir).is_err());
        // Shell metachars in a name stay one argv element (escaped
        // for the -t regex, never shell-interpolated).
        let s = VitestAdapter
            .rerun(&base, &[tid("tests/x.test.ts", &[], "a;rm")], &dir)
            .unwrap_or_else(|e| panic!("rerun: {e}"));
        assert!(s.argv.iter().any(|a| a.to_string_lossy().contains("a;rm")));
    }

    #[test]
    fn npx_vitest_detects_exact() {
        let m = ManifestSnapshot {
            root: std::env::temp_dir(),
        };
        let d = VitestAdapter
            .detect(&[os("npx"), os("vitest"), os("run")], &m)
            .unwrap_or_else(|| panic!("npx vitest run should detect"));
        assert_eq!(d.kind, DetectionKind::Exact);
        assert_eq!(d.framework, Framework::Vitest);
        assert_eq!(d.args_from, 3);
    }

    #[test]
    fn full_name_pattern_accepts_vitest3_and_vitest5_separators() {
        // vitest 3.2 `-t "a > b > c"` matched 0 tests on immer (live), so
        // `fasttest rerun` returned no_tests; vitest 3 joins with " ".
        let suite = vec!["regressions proxy (no freeze)".to_owned()];
        assert_eq!(
            full_name_pattern(&suite, "#646 set"),
            "regressions proxy \\(no freeze\\)(?: > | )#646 set"
        );
        assert_eq!(full_name_pattern(&[], "solo"), "solo");
    }
}
