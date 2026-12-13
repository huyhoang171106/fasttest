//! Golden adapter tests (VAL-ADAPT1-001/002/003/008): real captured
//! runner output under `tests/fixtures/<fw>/<case>/` parses to
//! `expected.json`. Independent per-case assertions below pin the
//! verdict/exit/verified outcomes from the ADR-021 probes; the
//! golden files pin the full projection. Bless with
//! `FASTTEST_BLESS=1` after eyeballing the diff.

use std::collections::BTreeMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use fasttest_core::adapters::cargo::CargoParser;
use fasttest_core::adapters::clippy::ClippyParser;
use fasttest_core::adapters::dotnet::DotnetParser;
use fasttest_core::adapters::eslint::EslintParser;
use fasttest_core::adapters::generic::GenericParser;
use fasttest_core::adapters::go::GoParser;
use fasttest_core::adapters::gradle::GradleParser;
use fasttest_core::adapters::igl::IglParser;
use fasttest_core::adapters::jest::JestParser;
use fasttest_core::adapters::maven::MavenParser;
use fasttest_core::adapters::nextest::NextestParser;
use fasttest_core::adapters::playwright::PlaywrightParser;
use fasttest_core::adapters::pytest::PytestParser;
use fasttest_core::adapters::ruff::RuffParser;
use fasttest_core::adapters::tsc::TscParser;
use fasttest_core::adapters::vitest::VitestParser;
use fasttest_core::{
    ArtifactInput, DeriveInput, ExitInfo, InvocationKind, ParseCtx, Parser, RunStatus, ScopeKind,
};
use regex::Regex;
use serde_json::{Value, json};

fn must<T, E: std::fmt::Debug>(r: Result<T, E>, what: &str) -> T {
    match r {
        Ok(v) => v,
        Err(e) => panic!("{what}: {e:?}"),
    }
}

fn fixtures_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures")
}

struct Fixture {
    framework: String,
    invocation: InvocationKind,
    exit: ExitInfo,
    doctests_present: bool,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    artifacts: Vec<ArtifactInput>,
}

fn read_fixture(fw: &str, case: &str) -> (Fixture, PathBuf) {
    let dir = fixtures_root().join(fw).join(case);
    let toml = must(
        std::fs::read_to_string(dir.join("fixture.toml")),
        "fixture.toml",
    );
    let mut kv: BTreeMap<String, String> = BTreeMap::new();
    for line in toml.lines() {
        if let Some((k, v)) = line.split_once('=') {
            kv.insert(k.trim().to_owned(), v.trim().trim_matches('"').to_owned());
        }
    }
    let get = |k: &str| kv.get(k).cloned().unwrap_or_default();
    let invocation = match get("invocation").as_str() {
        "build" => InvocationKind::Build,
        "lint" => InvocationKind::Lint,
        _ => InvocationKind::Test,
    };
    let exit_kind = get("exit_kind");
    let exit = if exit_kind == "timed_out" {
        ExitInfo::TimedOut
    } else if let Some(code) = exit_kind.strip_prefix("code:") {
        ExitInfo::Code(code.trim().parse().unwrap_or(-1))
    } else {
        ExitInfo::Code(-1)
    };
    let read_or_empty = |name: &str| std::fs::read(dir.join(name)).unwrap_or_default();
    let mut artifacts = Vec::new();
    let art_dir = dir.join("artifacts");
    if let Ok(entries) = std::fs::read_dir(&art_dir) {
        let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
        paths.sort();
        for p in paths {
            if p.is_file() {
                let name = p
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                artifacts.push(ArtifactInput {
                    name,
                    bytes: must(std::fs::read(&p), "artifact"),
                });
            }
        }
    }
    (
        Fixture {
            framework: get("framework"),
            invocation,
            exit,
            doctests_present: get("doctests_present") == "true",
            stdout: read_or_empty("raw.stdout"),
            stderr: read_or_empty("raw.stderr"),
            artifacts,
        },
        dir,
    )
}

fn parser_for(fw: &str) -> &'static dyn Parser {
    // Statics for trait objects.
    static CARGO: CargoParser = CargoParser;
    static NEXTTEST: NextestParser = NextestParser;
    static IGL: IglParser = IglParser;
    static PYTEST: PytestParser = PytestParser;
    static VITEST: VitestParser = VitestParser;
    static TSC: TscParser = TscParser;
    static GENERIC: GenericParser = GenericParser;
    static GO: GoParser = GoParser;
    static JEST: JestParser = JestParser;
    static ESLINT: EslintParser = EslintParser;
    static RUFF: RuffParser = RuffParser;
    static CLIPPY: ClippyParser = ClippyParser;
    static MAVEN: MavenParser = MavenParser;
    static GRADLE: GradleParser = GradleParser;
    static DOTNET: DotnetParser = DotnetParser;
    static PLAYWRIGHT: PlaywrightParser = PlaywrightParser;
    match fw {
        "nextest" | "junit" => &NEXTTEST,
        "igl" => &IGL,
        "pytest" => &PYTEST,
        "vitest" => &VITEST,
        "tsc" => &TSC,
        "generic" => &GENERIC,
        "go" => &GO,
        "jest" => &JEST,
        "eslint" => &ESLINT,
        "ruff" => &RUFF,
        "clippy" => &CLIPPY,
        "maven" => &MAVEN,
        "gradle" => &GRADLE,
        "dotnet" => &DOTNET,
        "playwright" => &PLAYWRIGHT,
        _ => &CARGO,
    }
}

fn normalize_str(s: &str) -> String {
    static PID: OnceLock<Regex> = OnceLock::new();
    static HASH: OnceLock<Regex> = OnceLock::new();
    static ROOT: OnceLock<Regex> = OnceLock::new();
    let pid = PID.get_or_init(|| must(Regex::new(r"thread '([^']*)' \(\d+\)"), "pid regex"));
    let hash = HASH.get_or_init(|| {
        must(
            Regex::new(r"([A-Za-z_][A-Za-z0-9_]*)-[0-9a-f]{16}\b"),
            "hash regex",
        )
    });
    let root = ROOT.get_or_init(|| {
        must(
            Regex::new(r"/tmp/fasttest-capture/[A-Za-z0-9_.-]+|/tmp/proj\b"),
            "root regex",
        )
    });
    static VHASH: OnceLock<Regex> = OnceLock::new();
    let vhash = VHASH.get_or_init(|| {
        must(
            Regex::new(r"run\.[A-Za-z0-9_-]{6,}\.js"),
            "vitest hash regex",
        )
    });
    static GOROOT: OnceLock<Regex> = OnceLock::new();
    let goroot = GOROOT.get_or_init(|| {
        must(
            Regex::new(r"/(?:[A-Za-z0-9_.-]+/)*?src/(testing|runtime)/"),
            "goroot regex",
        )
    });
    let s = pid.replace_all(s, "thread '$1' (PID)").into_owned();
    let s = hash.replace_all(&s, "$1-HASH").into_owned();
    let s = vhash.replace_all(&s, "run.HASH.js").into_owned();
    let s = goroot.replace_all(&s, "/$$GOROOT/src/$1/").into_owned();
    root.replace_all(&s, "$$PROJ").into_owned()
}

fn normalize(v: &Value) -> Value {
    match v {
        Value::String(s) => Value::String(normalize_str(s)),
        Value::Array(a) => Value::Array(a.iter().map(normalize).collect()),
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, val)| (k.clone(), normalize(val)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn projection(fw: &str, fx: &Fixture) -> Value {
    let parser = parser_for(fw);
    let mut ctx = ParseCtx::new(fx.exit, fx.invocation);
    ctx.artifacts = fx.artifacts.clone();
    if fw == "nextest" || fw == "junit" {
        ctx.doctest_capable = Some(fx.doctests_present);
    }
    let mut so = Cursor::new(fx.stdout.clone());
    let mut se = Cursor::new(fx.stderr.clone());
    let res = parser.parse(&mut so, &mut se, &ctx);

    let scope_kind = if fw == "generic" {
        ScopeKind::Wrap
    } else {
        ScopeKind::Full
    };
    let status = RunStatus::derive(DeriveInput {
        scope_kind,
        candidate_verdict: res.candidate_verdict,
        min_evidence: res.min_evidence,
        exit_agreement: res.exit_agreement,
        invocation: fx.invocation,
        tests_run: res.tests_run(),
        error_diagnostics: res.error_diagnostics(),
        doctests_complete: res.doctests_complete,
        // P5 plugin fixtures carry a hello record: V1's plugin
        // conjunct (ADR-017) then defeats verification exactly as
        // the binary derives it (VAL-PLUGIN-001).
        plugin_loaded: fx.artifacts.iter().any(|a| {
            a.name.ends_with("fasttest-plugin.jsonl")
                && fasttest_core::adapters::plugin_jsonl_has_hello(&a.bytes)
        }),
        allow_unverified: false,
        flaky_pass: false,
        allow_empty: false,
        scoped_pass: false,
    });

    let totals = &res.totals;
    let agreement = match &res.exit_agreement {
        fasttest_core::ExitAgreement::Agrees => "agrees".to_owned(),
        fasttest_core::ExitAgreement::Unknown => "unknown".to_owned(),
        fasttest_core::ExitAgreement::Contradicts(c) => {
            format!("contradicts:{}", c.group_kind())
        }
    };
    let diags: Vec<Value> = res
        .diagnostics
        .iter()
        .map(|d| must(serde_json::to_value(d), "diag json"))
        .collect();
    let outcomes: Vec<Value> = res
        .outcomes
        .iter()
        .map(|o| {
            json!({
                "test": must(serde_json::to_value(&o.test), "test json"),
                "outcome": must(serde_json::to_value(o.outcome), "outcome json"),
            })
        })
        .collect();
    normalize(&json!({
        "framework": fx.framework,
        "invocation": must(serde_json::to_value(fx.invocation), "inv json"),
        "totals": {
            "passed": totals.passed, "failed": totals.failed, "errored": totals.errored,
            "skipped": totals.skipped, "flaky": totals.flaky, "xfailed": totals.xfailed,
            "xpassed": totals.xpassed, "timeout": totals.timeout, "not_run": totals.not_run,
        },
        "tests_run": res.tests_run(),
        "candidate_verdict": must(serde_json::to_value(res.candidate_verdict), "verdict json"),
        "exit_agreement": agreement,
        "min_evidence": must(serde_json::to_value(res.min_evidence), "evidence json"),
        "doctests_complete": res.doctests_complete,
        "incomplete": res.incomplete,
        "warnings": res.warnings,
        "lint_warnings": res.lint_warnings,
        "diagnostics": diags,
        "outcomes": outcomes,
        "status": {
            "verdict": must(serde_json::to_value(status.verdict()), "status verdict"),
            "verified": status.verified(),
            "exit_code": status.exit_code(),
        },
    }))
}

/// (framework, case, passed, failed, skipped, candidate, verified, exit, warning-substr or "")
#[allow(clippy::too_many_arguments)]
fn check(
    fw: &str,
    case: &str,
    passed: u32,
    failed: u32,
    skipped: u32,
    candidate: &str,
    verified: bool,
    exit_code: u64,
    warning: &str,
) {
    let (fx, dir) = read_fixture(fw, case);
    let actual = projection(fw, &fx);
    let t = &actual["totals"];
    assert_eq!(t["passed"], passed, "{fw}/{case} passed: {actual}");
    assert_eq!(t["failed"], failed, "{fw}/{case} failed");
    assert_eq!(t["skipped"], skipped, "{fw}/{case} skipped");
    assert_eq!(
        actual["candidate_verdict"].as_str(),
        Some(candidate),
        "{fw}/{case} candidate"
    );
    assert_eq!(
        actual["status"]["verified"], verified,
        "{fw}/{case} verified"
    );
    assert_eq!(
        actual["status"]["exit_code"], exit_code,
        "{fw}/{case} exit_code"
    );
    if !warning.is_empty() {
        let ws: Vec<&str> = actual["warnings"]
            .as_array()
            .unwrap_or_else(|| panic!("warnings array"))
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(
            ws.iter().any(|w| w.contains(warning)),
            "{fw}/{case} warnings {ws:?} should contain {warning}"
        );
    }
    // Golden file compare / bless.
    let expected_path = dir.join("expected.json");
    if std::env::var_os("FASTTEST_BLESS").is_some() {
        let text = must(serde_json::to_string_pretty(&actual), "pretty");
        must(
            std::fs::write(&expected_path, format!("{text}\n")),
            "write golden",
        );
        return;
    }
    let expected_text = must(
        std::fs::read_to_string(&expected_path),
        "expected.json (bless with FASTTEST_BLESS=1)",
    );
    let expected: Value = must(serde_json::from_str(&expected_text), "expected parse");
    assert_eq!(
        actual, expected,
        "{fw}/{case} golden mismatch (eyeball, then FASTTEST_BLESS=1)"
    );
}

#[test]
fn cargo_goldens() {
    check("cargo", "pass", 3, 0, 1, "passed", true, 0, "");
    check(
        "cargo",
        "fail",
        1,
        1,
        1,
        "failed",
        false,
        1,
        "doctests_not_run",
    );
    check(
        "cargo",
        "multi-fail-same-root",
        0,
        2,
        1,
        "failed",
        false,
        1,
        "",
    );
    check("cargo", "collection", 0, 0, 0, "failed", false, 1, "");
    check("cargo", "unicode", 2, 2, 1, "failed", false, 1, "");
    check("cargo", "parametrized", 10, 1, 1, "failed", false, 1, "");
    check("cargo", "huge", 1202, 2, 1, "failed", false, 1, "");
    check("cargo", "empty", 0, 0, 0, "no_tests", false, 5, "");
    check("cargo", "timeout-partial", 2, 0, 1, "timeout", false, 4, "");
    check(
        "cargo",
        "multi",
        4,
        0,
        0,
        "passed",
        false,
        7,
        "duplicate_test_names",
    );
    check(
        "cargo",
        "multi-fail",
        2,
        2,
        0,
        "failed",
        false,
        1,
        "duplicate_test_names",
    );
    check("cargo", "doctest-fail", 0, 1, 0, "failed", false, 1, "");
    check("cargo", "build-fail", 0, 0, 0, "failed", false, 1, "");
    check("cargo", "check-fail", 0, 0, 0, "failed", false, 1, "");
    check("cargo", "clippy-warn", 0, 0, 0, "passed", true, 0, "");
    check(
        "cargo",
        "malformed",
        1,
        1,
        0,
        "failed",
        false,
        1,
        "parse_error",
    );
}

#[test]
fn nextest_goldens() {
    check(
        "nextest",
        "pass",
        2,
        0,
        0,
        "passed",
        false,
        7,
        "doctests_not_run",
    );
    check(
        "nextest",
        "fail",
        1,
        1,
        0,
        "failed",
        false,
        1,
        "doctests_not_run",
    );
    check("nextest", "multi", 0, 2, 0, "failed", false, 1, "");
    check(
        "nextest",
        "collection",
        0,
        0,
        0,
        "failed",
        false,
        1,
        "junit_missing_text_fallback",
    );
    check("nextest", "unicode", 2, 2, 0, "failed", false, 1, "");
    check("nextest", "parametrized", 10, 1, 0, "failed", false, 1, "");
    check("nextest", "huge", 1202, 2, 0, "failed", false, 1, "");
    check("nextest", "empty", 0, 0, 0, "no_tests", false, 5, "");
    check(
        "nextest",
        "timeout-partial",
        2,
        0,
        0,
        "timeout",
        false,
        4,
        "junit_missing_text_fallback",
    );
    check("nextest", "multi-ws", 3, 1, 0, "failed", false, 1, "");
    // VAL-CORE-007: real nextest capture with `.config/nextest.toml`
    // `retries = 1`. junit.xml carries `<flakyFailure>` and the run
    // exits 0; the candidate must be `PassedWithFlaky`, never a
    // verified `Passed` (the previous false green).
    check(
        "nextest",
        "flaky",
        3,
        0,
        0,
        "passed_with_flaky",
        false,
        1,
        "doctests_not_run",
    );
    check(
        "nextest",
        "malformed",
        1,
        1,
        0,
        "failed",
        false,
        1,
        "parse_error",
    );
}

#[test]
fn igl_goldens() {
    check("igl", "pass", 3, 0, 1, "passed", true, 0, "");
    check("igl", "fail", 1, 1, 1, "failed", false, 1, "");
    check(
        "igl",
        "multi-fail-same-root",
        0,
        2,
        1,
        "failed",
        false,
        1,
        "",
    );
    // igl still runs doctests when the lib-test target fails to
    // compile (real captured behavior), hence passed=1.
    check("igl", "collection", 1, 0, 0, "failed", false, 1, "");
    check("igl", "unicode", 2, 2, 1, "failed", false, 1, "");
    check("igl", "parametrized", 10, 1, 1, "failed", false, 1, "");
    check("igl", "huge", 1202, 2, 1, "failed", false, 1, "");
    check("igl", "empty", 0, 0, 0, "no_tests", false, 5, "");
    check("igl", "timeout-partial", 0, 0, 0, "timeout", false, 4, "");
    check("igl", "multi", 4, 0, 0, "passed", true, 0, "");
    check("igl", "multi-fail", 2, 2, 0, "failed", false, 1, "");
    check("igl", "doctest-fail", 0, 1, 0, "failed", false, 1, "");
    check("igl", "build-fail", 0, 0, 0, "failed", false, 1, "");
    check("igl", "check-fail", 0, 0, 0, "failed", false, 1, "");
    check("igl", "clippy-warn", 0, 0, 0, "passed", true, 0, "");
    check(
        "igl",
        "malformed",
        1,
        1,
        0,
        "failed",
        false,
        1,
        "parse_error",
    );
}

#[test]
fn junit_goldens() {
    check(
        "junit",
        "pass",
        2,
        0,
        0,
        "passed",
        false,
        7,
        "doctests_not_run",
    );
    check("junit", "fail", 1, 1, 0, "failed", false, 1, "");
    check("junit", "huge", 1202, 2, 0, "failed", false, 1, "");
    check(
        "junit",
        "malformed",
        1,
        1,
        0,
        "failed",
        false,
        1,
        "parse_error",
    );
}

#[test]
fn pytest_goldens() {
    check("pytest", "pass", 2, 0, 1, "passed", true, 0, "");
    check("pytest", "fail", 1, 1, 1, "failed", false, 1, "");
    check(
        "pytest",
        "multi-fail-same-root",
        0,
        2,
        1,
        "failed",
        false,
        1,
        "",
    );
    check("pytest", "collection", 0, 0, 0, "failed", false, 1, "");
    check("pytest", "unicode", 2, 2, 1, "failed", false, 1, "");
    check("pytest", "parametrized", 10, 1, 1, "failed", false, 1, "");
    check(
        "pytest",
        "two-class-same-name",
        3,
        2,
        0,
        "failed",
        false,
        1,
        "",
    );
    check("pytest", "huge", 1200, 2, 0, "failed", false, 1, "");
    check("pytest", "empty", 0, 0, 0, "no_tests", false, 5, "");
    check(
        "pytest",
        "timeout-partial",
        0,
        0,
        0,
        "timeout",
        false,
        4,
        "junit_missing_text_fallback",
    );
    check(
        "pytest",
        "malformed",
        1,
        1,
        0,
        "failed",
        false,
        1,
        "parse_error",
    );
    // P5 reporter plugin (ADR-017): JSONL hello present, so the
    // plugin path is structured but never verified (exit 7 pass).
    check("pytest", "plugin-pass", 3, 0, 1, "passed", false, 7, "");
    check("pytest", "plugin-fail", 4, 2, 1, "failed", false, 1, "");
    check(
        "pytest",
        "plugin-collection",
        0,
        0,
        0,
        "failed",
        false,
        1,
        "",
    );
    check("pytest", "plugin-fallback", 4, 2, 1, "failed", false, 1, "");
    check("pytest", "plugin-xdist", 4, 2, 1, "failed", false, 1, "");
}

/// VAL-PLUGIN-001/002: missing hello falls back to JUnit with
/// verdict/counts identical to the plugin run; the xdist run
/// accounts every test exactly once with the same totals.
#[test]
fn plugin_fallback_and_xdist_match_plugin_totals() {
    let outcome_ids = |case: &str| -> (Value, Vec<Value>) {
        let (fx, _) = read_fixture("pytest", case);
        let actual = projection("pytest", &fx);
        let mut ids: Vec<Value> = actual["outcomes"]
            .as_array()
            .unwrap_or_else(|| panic!("outcomes array"))
            .iter()
            .map(|o| {
                json!({
                    "id": o["test"],
                    "outcome": o["outcome"],
                })
            })
            .collect();
        ids.sort_by_key(|v| v.to_string());
        (actual["totals"].clone(), ids)
    };
    let (plugin_totals, plugin_ids) = outcome_ids("plugin-fail");
    let (fallback_totals, fallback_ids) = outcome_ids("plugin-fallback");
    assert_eq!(fallback_totals, plugin_totals, "fallback totals");
    assert_eq!(fallback_ids, plugin_ids, "fallback outcome ids");
    let (xdist_totals, xdist_ids) = outcome_ids("plugin-xdist");
    assert_eq!(xdist_totals, plugin_totals, "xdist totals");
    assert_eq!(xdist_ids, plugin_ids, "xdist outcome ids (exactly once)");
}

/// VAL-ADAPT1-004: rerun ids come from `-rfE` lines, so a class
/// test's stored TestId reconstructs the node id (JUnit classname
/// is dotted and cannot).
#[test]
fn pytest_rerun_ids_from_rfe() {
    let (fx, _) = read_fixture("pytest", "fail");
    let actual = projection("pytest", &fx);
    let outcomes = actual["outcomes"]
        .as_array()
        .unwrap_or_else(|| panic!("outcomes"));
    let failed: Vec<&Value> = outcomes
        .iter()
        .filter(|o| o["outcome"] == "failed")
        .collect();
    assert_eq!(failed.len(), 1);
    let t = &failed[0]["test"];
    assert_eq!(t["file"], "test_probe.py");
    assert_eq!(t["name"], "test_passes_two");
    // The -rfE node id for the parametrized case keeps params.
    let (fx2, _) = read_fixture("pytest", "parametrized");
    let actual2 = projection("pytest", &fx2);
    let outs2 = actual2["outcomes"]
        .as_array()
        .unwrap_or_else(|| panic!("outcomes"));
    let bad: Vec<&Value> = outs2
        .iter()
        .filter(|o| o["test"]["params"] == "bad")
        .collect();
    assert_eq!(bad.len(), 1, "parametrized params preserved separately");
}

/// VAL-ADAPT1-004/011 regression (scrutiny round 1): two classes in
/// one file with the same parametrized method (`test_check[bad]`
/// in both `TestAlpha` and `TestBeta`) must keep distinct TestIds
/// in outcomes AND diagnostics. The `-rfE` remap requires suite
/// equality, otherwise the second summary line overwrites the
/// first identity and rerun targets only one class.
#[test]
fn pytest_two_class_same_name_distinct_ids() {
    let (fx, _) = read_fixture("pytest", "two-class-same-name");
    let actual = projection("pytest", &fx);
    let nodeids = |t: &Value| -> String {
        let suite: Vec<&str> = t["suite"]
            .as_array()
            .unwrap_or_else(|| panic!("suite array"))
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let params = t["params"].as_str().unwrap_or_default();
        let suffix = if params.is_empty() {
            String::new()
        } else {
            format!("[{params}]")
        };
        let mut out = format!("{}::", t["file"].as_str().unwrap_or_default());
        if !suite.is_empty() {
            out.push_str(&suite.join("::"));
            out.push_str("::");
        }
        out.push_str(t["name"].as_str().unwrap_or_default());
        out.push_str(&suffix);
        out
    };
    let outcome_ids: Vec<String> = actual["outcomes"]
        .as_array()
        .unwrap_or_else(|| panic!("outcomes"))
        .iter()
        .filter(|o| o["outcome"] == "failed")
        .map(|o| nodeids(&o["test"]))
        .collect();
    assert_eq!(
        outcome_ids,
        vec![
            "test_two_class.py::TestAlpha::test_check[bad]".to_owned(),
            "test_two_class.py::TestBeta::test_check[bad]".to_owned(),
        ],
        "failed outcomes keep distinct per-class TestIds"
    );
    let diag_ids: Vec<String> = actual["diagnostics"]
        .as_array()
        .unwrap_or_else(|| panic!("diagnostics"))
        .iter()
        .filter_map(|d| d["test"].as_object().map(|_| nodeids(&d["test"])))
        .collect();
    assert_eq!(
        diag_ids, outcome_ids,
        "diagnostics carry the same distinct per-class TestIds"
    );
}

#[test]
fn vitest_goldens() {
    check("vitest", "pass", 3, 0, 1, "passed", true, 0, "");
    check("vitest", "fail", 2, 1, 1, "failed", false, 1, "");
    check(
        "vitest",
        "multi-fail-same-root",
        1,
        2,
        1,
        "failed",
        false,
        1,
        "",
    );
    check("vitest", "collection", 0, 0, 0, "failed", false, 1, "");
    check("vitest", "unicode", 1, 2, 0, "failed", false, 1, "");
    check("vitest", "parametrized", 8, 1, 0, "failed", false, 1, "");
    check("vitest", "huge", 1200, 2, 0, "failed", false, 1, "");
    check("vitest", "empty", 0, 0, 0, "no_tests", false, 5, "");
    check(
        "vitest",
        "timeout-partial",
        0,
        0,
        0,
        "timeout",
        false,
        4,
        "artifact_missing_text_fallback",
    );
    check(
        "vitest",
        "malformed",
        0,
        0,
        0,
        "failed",
        false,
        1,
        "parse_error",
    );
    // P5 vitest reporter (ADR-017): JSONL events + exact ids;
    // a pass is unverified because a plugin was loaded.
    check("vitest", "plugin-pass", 2, 0, 0, "passed", false, 7, "");
    check("vitest", "plugin-fail", 1, 1, 1, "failed", false, 1, "");
}

#[test]
fn tsc_goldens() {
    check("tsc", "pass", 0, 0, 0, "passed", true, 0, "");
    check("tsc", "fail", 0, 0, 0, "failed", false, 1, "");
    check(
        "tsc",
        "multi-fail-same-root",
        0,
        0,
        0,
        "failed",
        false,
        1,
        "",
    );
    check("tsc", "collection", 0, 0, 0, "failed", false, 1, "");
    check("tsc", "empty", 0, 0, 0, "failed", false, 1, "");
    check("tsc", "unicode", 0, 0, 0, "failed", false, 1, "");
    check("tsc", "parametrized", 0, 0, 0, "failed", false, 1, "");
    check("tsc", "huge", 0, 0, 0, "failed", false, 1, "");
    check("tsc", "timeout-partial", 0, 0, 0, "timeout", false, 4, "");
    check("tsc", "malformed", 0, 0, 0, "failed", false, 1, "");
}

#[test]
fn generic_goldens() {
    // Wrap scope + heuristic evidence: a pass exits 7, never 0.
    check(
        "generic",
        "pass",
        0,
        0,
        0,
        "passed",
        false,
        7,
        "heuristic_evidence",
    );
    check("generic", "empty", 0, 0, 0, "passed", false, 7, "");
    check("generic", "fail", 0, 0, 0, "failed", false, 1, "");
    check(
        "generic",
        "multi-fail-same-root",
        0,
        0,
        0,
        "failed",
        false,
        1,
        "",
    );
    check("generic", "collection", 0, 0, 0, "failed", false, 1, "");
    check("generic", "unicode", 0, 0, 0, "failed", false, 1, "");
    check("generic", "parametrized", 0, 0, 0, "failed", false, 1, "");
    check("generic", "huge", 0, 0, 0, "failed", false, 1, "");
    check(
        "generic",
        "timeout-partial",
        0,
        0,
        0,
        "timeout",
        false,
        4,
        "",
    );
    check("generic", "malformed", 0, 0, 0, "failed", false, 1, "");
}

/// VAL-ADAPT1-009: every Tier-1 framework carries the full case
/// matrix with version-stamped fixture.toml files (only
/// `malformed/` may be hand-written).
#[test]
fn tier1_fixture_matrix_present() {
    let matrix: &[(&str, &[&str])] = &[
        (
            "cargo",
            &[
                "pass",
                "fail",
                "multi-fail-same-root",
                "collection",
                "timeout-partial",
                "empty",
                "malformed",
                "huge",
                "parametrized",
                "unicode",
            ],
        ),
        (
            "nextest",
            &[
                "pass",
                "fail",
                "flaky",
                "multi",
                "collection",
                "timeout-partial",
                "empty",
                "malformed",
                "huge",
                "parametrized",
                "unicode",
            ],
        ),
        (
            "igl",
            &[
                "pass",
                "fail",
                "multi-fail-same-root",
                "collection",
                "timeout-partial",
                "empty",
                "malformed",
                "huge",
                "parametrized",
                "unicode",
            ],
        ),
        (
            "pytest",
            &[
                "pass",
                "fail",
                "multi-fail-same-root",
                "collection",
                "timeout-partial",
                "empty",
                "malformed",
                "huge",
                "parametrized",
                "unicode",
            ],
        ),
        (
            "vitest",
            &[
                "pass",
                "fail",
                "multi-fail-same-root",
                "collection",
                "timeout-partial",
                "empty",
                "malformed",
                "huge",
                "parametrized",
                "unicode",
            ],
        ),
        (
            "tsc",
            &[
                "pass",
                "fail",
                "multi-fail-same-root",
                "collection",
                "timeout-partial",
                "empty",
                "malformed",
                "huge",
                "parametrized",
                "unicode",
            ],
        ),
        (
            "generic",
            &[
                "pass",
                "fail",
                "multi-fail-same-root",
                "collection",
                "timeout-partial",
                "empty",
                "malformed",
                "huge",
                "parametrized",
                "unicode",
            ],
        ),
    ];
    for (fw, cases) in matrix {
        for case in *cases {
            let dir = fixtures_root().join(fw).join(case);
            assert!(dir.is_dir(), "{fw}/{case} missing");
            for f in ["raw.stdout", "raw.stderr", "fixture.toml"] {
                assert!(dir.join(f).exists(), "{fw}/{case}/{f} missing");
            }
            let toml = std::fs::read_to_string(dir.join("fixture.toml"))
                .unwrap_or_else(|e| panic!("{fw}/{case} fixture.toml: {e}"));
            for key in ["runner_version", "command", "captured_at", "exit_kind"] {
                assert!(toml.contains(key), "{fw}/{case} fixture.toml lacks {key}");
            }
        }
    }
}

#[test]
fn go_goldens() {
    check("go", "pass", 2, 0, 1, "passed", true, 0, "");
    check("go", "fail", 1, 1, 0, "failed", false, 1, "");
    check(
        "go",
        "multi-fail-same-root",
        0,
        52,
        0,
        "failed",
        false,
        1,
        "",
    );
    check("go", "collection", 0, 0, 0, "failed", false, 1, "");
    check("go", "crash", 0, 1, 0, "failed", false, 1, "");
    check("go", "timeout-partial", 2, 0, 0, "timeout", false, 4, "");
    check("go", "empty", 0, 0, 0, "no_tests", false, 5, "");
    check("go", "malformed", 1, 0, 0, "failed", false, 1, "");
    check("go", "huge", 1200, 2, 0, "failed", false, 1, "");
    check("go", "parametrized", 9, 1, 0, "failed", false, 1, "");
    check("go", "unicode", 1, 1, 0, "failed", false, 1, "");
}

#[test]
fn jest_goldens() {
    check("jest", "pass", 1, 0, 1, "passed", true, 0, "");
    check("jest", "fail", 1, 1, 0, "failed", false, 1, "");
    check(
        "jest",
        "multi-fail-same-root",
        0,
        51,
        0,
        "failed",
        false,
        1,
        "",
    );
    check("jest", "collection", 0, 0, 0, "failed", false, 1, "");
    check(
        "jest",
        "timeout-partial",
        0,
        0,
        0,
        "timeout",
        false,
        4,
        "artifact_missing_text_fallback",
    );
    check("jest", "empty", 0, 0, 0, "no_tests", false, 5, "");
    check(
        "jest",
        "malformed",
        0,
        0,
        0,
        "failed",
        false,
        1,
        "parse_error",
    );
    check("jest", "huge", 1200, 2, 0, "failed", false, 1, "");
    check("jest", "parametrized", 3, 1, 0, "failed", false, 1, "");
    check("jest", "unicode", 1, 1, 0, "failed", false, 1, "");
    // P5 jest reporter (ADR-017): JSONL events alongside the
    // default reporter; a pass is unverified (plugin loaded).
    check("jest", "plugin-pass", 1, 0, 0, "passed", false, 7, "");
    check("jest", "plugin-fail", 1, 1, 0, "failed", false, 1, "");
}

#[test]
fn eslint_goldens() {
    check("eslint", "pass", 0, 0, 0, "passed", true, 0, "");
    check("eslint", "fail", 0, 0, 0, "failed", false, 1, "");
    check(
        "eslint",
        "multi-fail-same-root",
        0,
        0,
        0,
        "failed",
        false,
        1,
        "",
    );
    check("eslint", "collection", 0, 0, 0, "failed", false, 1, "");
    check(
        "eslint",
        "timeout-partial",
        0,
        0,
        0,
        "timeout",
        false,
        4,
        "",
    );
    check("eslint", "empty", 0, 0, 0, "passed", true, 0, "");
    check(
        "eslint",
        "malformed",
        0,
        0,
        0,
        "failed",
        false,
        1,
        "parse_error",
    );
    check("eslint", "huge", 0, 0, 0, "failed", false, 1, "");
    check("eslint", "parametrized", 0, 0, 0, "failed", false, 1, "");
    check("eslint", "unicode", 0, 0, 0, "failed", false, 1, "");
}

#[test]
fn ruff_goldens() {
    check("ruff", "pass", 0, 0, 0, "passed", true, 0, "");
    check("ruff", "fail", 0, 0, 0, "failed", false, 1, "");
    check(
        "ruff",
        "multi-fail-same-root",
        0,
        0,
        0,
        "failed",
        false,
        1,
        "",
    );
    check("ruff", "collection", 0, 0, 0, "failed", false, 1, "");
    check("ruff", "timeout-partial", 0, 0, 0, "timeout", false, 4, "");
    check("ruff", "empty", 0, 0, 0, "passed", true, 0, "");
    check(
        "ruff",
        "malformed",
        0,
        0,
        0,
        "failed",
        false,
        1,
        "parse_error",
    );
    check("ruff", "huge", 0, 0, 0, "failed", false, 1, "");
    check("ruff", "parametrized", 0, 0, 0, "failed", false, 1, "");
    check("ruff", "unicode", 0, 0, 0, "failed", false, 1, "");
}

#[test]
fn clippy_goldens() {
    check("clippy", "pass", 0, 0, 0, "passed", true, 0, "");
    check("clippy", "fail", 0, 0, 0, "failed", false, 1, "");
    check(
        "clippy",
        "multi-fail-same-root",
        0,
        0,
        0,
        "failed",
        false,
        1,
        "",
    );
    check("clippy", "collection", 0, 0, 0, "failed", false, 1, "");
    check(
        "clippy",
        "timeout-partial",
        0,
        0,
        0,
        "timeout",
        false,
        4,
        "",
    );
    check("clippy", "empty", 0, 0, 0, "passed", true, 0, "");
    check("clippy", "malformed", 0, 0, 0, "failed", false, 1, "");
    check("clippy", "huge", 0, 0, 0, "failed", false, 1, "");
    check("clippy", "parametrized", 0, 0, 0, "failed", false, 1, "");
    check("clippy", "unicode", 0, 0, 0, "failed", false, 1, "");
}

#[test]
fn maven_goldens() {
    check("maven", "pass", 2, 0, 0, "passed", true, 0, "");
    check("maven", "fail", 1, 1, 0, "failed", false, 1, "");
    check(
        "maven",
        "multi-fail-same-root",
        0,
        51,
        0,
        "failed",
        false,
        1,
        "",
    );
    check(
        "maven",
        "collection",
        0,
        0,
        0,
        "failed",
        false,
        1,
        "junit_missing_text_fallback",
    );
    check(
        "maven",
        "timeout-partial",
        0,
        0,
        0,
        "timeout",
        false,
        4,
        "junit_missing_text_fallback",
    );
    check(
        "maven",
        "empty",
        0,
        0,
        0,
        "no_tests",
        false,
        5,
        "junit_missing_text_fallback",
    );
    check(
        "maven",
        "malformed",
        1,
        0,
        0,
        "failed",
        false,
        1,
        "parse_error",
    );
    check("maven", "huge", 1200, 2, 0, "failed", false, 1, "");
    check("maven", "parametrized", 4, 2, 0, "failed", false, 1, "");
    check("maven", "unicode", 1, 1, 0, "failed", false, 1, "");
}

#[test]
fn gradle_goldens() {
    check("gradle", "pass", 2, 0, 0, "passed", true, 0, "");
    check("gradle", "fail", 1, 1, 0, "failed", false, 1, "");
    check(
        "gradle",
        "multi-fail-same-root",
        0,
        51,
        0,
        "failed",
        false,
        1,
        "",
    );
    check(
        "gradle",
        "collection",
        0,
        0,
        0,
        "failed",
        false,
        1,
        "junit_missing_text_fallback",
    );
    check(
        "gradle",
        "timeout-partial",
        0,
        0,
        0,
        "timeout",
        false,
        4,
        "junit_missing_text_fallback",
    );
    check(
        "gradle",
        "empty",
        0,
        0,
        0,
        "no_tests",
        false,
        5,
        "junit_missing_text_fallback",
    );
    check(
        "gradle",
        "malformed",
        1,
        0,
        0,
        "failed",
        false,
        1,
        "parse_error",
    );
    check("gradle", "huge", 1200, 2, 0, "failed", false, 1, "");
    check("gradle", "parametrized", 4, 2, 0, "failed", false, 1, "");
    check("gradle", "unicode", 1, 1, 0, "failed", false, 1, "");
}

#[test]
fn dotnet_goldens() {
    check("dotnet", "pass", 2, 0, 1, "passed", true, 0, "");
    check("dotnet", "fail", 1, 1, 0, "failed", false, 1, "");
    check(
        "dotnet",
        "multi-fail-same-root",
        0,
        51,
        0,
        "failed",
        false,
        1,
        "",
    );
    check(
        "dotnet",
        "collection",
        0,
        0,
        0,
        "failed",
        false,
        1,
        "artifact_missing_text_fallback",
    );
    check(
        "dotnet",
        "timeout-partial",
        0,
        0,
        0,
        "timeout",
        false,
        4,
        "artifact_missing_text_fallback",
    );
    check("dotnet", "empty", 0, 0, 0, "no_tests", false, 5, "");
    check(
        "dotnet",
        "malformed",
        1,
        0,
        0,
        "failed",
        false,
        1,
        "parse_error",
    );
    check("dotnet", "huge", 1200, 2, 0, "failed", false, 1, "");
    check("dotnet", "parametrized", 4, 2, 0, "failed", false, 1, "");
    check("dotnet", "unicode", 1, 1, 0, "failed", false, 1, "");
}

#[test]
fn playwright_goldens() {
    check("playwright", "pass", 2, 0, 1, "passed", true, 0, "");
    check("playwright", "fail", 1, 1, 0, "failed", false, 1, "");
    check(
        "playwright",
        "multi-fail-same-root",
        0,
        51,
        0,
        "failed",
        false,
        1,
        "",
    );
    check("playwright", "collection", 0, 0, 0, "failed", false, 1, "");
    check(
        "playwright",
        "timeout-partial",
        0,
        2,
        0,
        "timeout",
        false,
        4,
        "junit_missing_text_fallback",
    );
    check("playwright", "empty", 0, 0, 0, "no_tests", false, 5, "");
    check(
        "playwright",
        "malformed",
        1,
        0,
        0,
        "failed",
        false,
        1,
        "parse_error",
    );
    check("playwright", "huge", 400, 2, 0, "failed", false, 1, "");
    check(
        "playwright",
        "parametrized",
        4,
        2,
        0,
        "failed",
        false,
        1,
        "",
    );
    check("playwright", "unicode", 1, 1, 0, "failed", false, 1, "");
}

/// VAL-ADAPT2-001 matrix presence (mirrors the Tier-1 matrix):
/// every Tier-2 framework ships the full case set captured from
/// real runners (malformed hand-written excepted).
#[test]
fn tier2_fixture_matrix_present() {
    let base: &[&str] = &[
        "pass",
        "fail",
        "multi-fail-same-root",
        "collection",
        "timeout-partial",
        "empty",
        "malformed",
        "huge",
        "parametrized",
        "unicode",
    ];
    for fw in [
        "go",
        "jest",
        "eslint",
        "ruff",
        "clippy",
        "maven",
        "gradle",
        "dotnet",
        "playwright",
    ] {
        let mut cases: Vec<&str> = base.to_vec();
        if fw == "go" {
            cases.push("crash");
        }
        for case in cases {
            let dir = fixtures_root().join(fw).join(case);
            assert!(dir.is_dir(), "{fw}/{case} missing");
            for f in ["raw.stdout", "raw.stderr", "fixture.toml"] {
                assert!(dir.join(f).exists(), "{fw}/{case}/{f} missing");
            }
            let toml = std::fs::read_to_string(dir.join("fixture.toml"))
                .unwrap_or_else(|e| panic!("{fw}/{case} fixture.toml: {e}"));
            for key in ["runner_version", "command", "captured_at", "exit_kind"] {
                assert!(toml.contains(key), "{fw}/{case} fixture.toml lacks {key}");
            }
        }
    }
}

/// VAL-ADAPT2-003 robustness: Tier-2 parsers never panic on
/// truncated/mutated streams or artifacts (byte-boundary and
/// slice arithmetic regressions included).
#[test]
fn tier2_parsers_never_panic_on_truncation() {
    let cases = [
        "pass",
        "fail",
        "multi-fail-same-root",
        "collection",
        "timeout-partial",
        "empty",
        "malformed",
        "huge",
        "parametrized",
        "unicode",
    ];
    for fw in [
        "go",
        "jest",
        "eslint",
        "ruff",
        "clippy",
        "maven",
        "gradle",
        "dotnet",
        "playwright",
    ] {
        for case in cases {
            let dir = fixtures_root().join(fw).join(case);
            if !dir.join("fixture.toml").exists() {
                continue;
            }
            let (fx, _) = read_fixture(fw, case);
            let parser = parser_for(fw);
            let cuts = [
                0usize,
                1,
                7,
                64,
                fx.stdout.len() / 2,
                fx.stdout.len().saturating_sub(1),
            ];
            for cut in cuts {
                let mut ctx = ParseCtx::new(fx.exit, fx.invocation);
                ctx.artifacts = fx
                    .artifacts
                    .iter()
                    .map(|a| ArtifactInput {
                        name: a.name.clone(),
                        bytes: a.bytes[..a.bytes.len() / 2].to_vec(),
                    })
                    .collect();
                let mut so = Cursor::new(fx.stdout[..cut.min(fx.stdout.len())].to_vec());
                let mut se = Cursor::new(fx.stderr.clone());
                let _ = parser.parse(&mut so, &mut se, &ctx);
            }
        }
    }
}

/// VAL-ADAPT1-008: the same JUnit bytes parsed directly and through
/// the nextest adapter yield identical totals and outcomes.
#[test]
fn junit_identical_across_reporters() {
    use fasttest_core::adapters::junit::{JunitCtx, parse_junit};
    for case in ["pass", "fail", "huge"] {
        let (fx, _) = read_fixture("junit", case);
        let xml = fx
            .artifacts
            .iter()
            .find(|a| a.name.ends_with(".xml"))
            .unwrap_or_else(|| panic!("junit artifact {case}"));
        let direct = parse_junit(&xml.bytes, &JunitCtx::new(fasttest_core::Ecosystem::Rust));
        let direct_totals = fasttest_core::TestTotals::from_outcomes(&direct.records);

        let parser = NextestParser;
        let mut ctx = ParseCtx::new(fx.exit, InvocationKind::Test);
        ctx.artifacts = fx.artifacts.clone();
        let mut so = Cursor::new(fx.stdout.clone());
        let mut se = Cursor::new(fx.stderr.clone());
        let via = parser.parse(&mut so, &mut se, &ctx);
        assert_eq!(via.totals, direct_totals, "junit/{case} totals diverge");
        assert_eq!(
            via.outcomes.len(),
            direct.records.len(),
            "junit/{case} outcomes diverge"
        );
        assert_eq!(
            via.diagnostics.len(),
            direct.diagnostics.len(),
            "junit/{case} diagnostics diverge"
        );
    }
}

/// VAL-ADAPT1-003: the same test has the same canonical TestId under
/// cargo, nextest and igl (history continuity across Rust runners).
#[test]
fn canonical_test_id_across_rust_runners() {
    let mut ids: Vec<Value> = Vec::new();
    for fw in ["cargo", "nextest", "igl"] {
        let (fx, _) = read_fixture(fw, "pass");
        let actual = projection(fw, &fx);
        let mine: Vec<&Value> = actual["outcomes"]
            .as_array()
            .unwrap_or_else(|| panic!("outcomes"))
            .iter()
            .filter(|o| o["test"]["name"] == "tests::passes_one")
            .collect();
        assert_eq!(mine.len(), 1, "{fw} passes_one outcome count");
        ids.push(mine[0]["test"].clone());
    }
    assert_eq!(ids[0]["ecosystem"], "rust");
    assert_eq!(ids[0], ids[1], "cargo and nextest TestId must match");
    assert_eq!(ids[0], ids[2], "cargo and igl TestId must match");
}
