//! Live rerun proofs (VAL-CLI-006, feature note 3): real runners,
//! exact failed-id sets. Environment-gated runners (nextest,
//! vitest) skip loudly when the toolchain is unavailable.

use super::common::{Fixture, get, get_str, get_u64};

fn totals(env: &serde_json::Value) -> (u64, u64, u64) {
    let totals = get(get(env, "data"), "totals");
    (
        get_u64(totals, "passed"),
        get_u64(totals, "failed"),
        get_u64(totals, "skipped"),
    )
}

fn assert_rerun_scope(env: &serde_json::Value, parent: &str) {
    let status = get(env, "status");
    let scope = get(status, "scope");
    assert_eq!(get_str(scope, "kind"), "rerun");
    assert_eq!(get_str(scope, "of"), parent);
    assert_eq!(status["verified"].as_bool(), Some(false));
}

#[test]
fn rerun_pytest_exact_live() {
    let fx = super::common::run_pytest_fixture("rerunpytest");
    let out = fx.ft(&["run", "--json"]);
    assert_eq!(out.exit, 1);
    let parent = get_str(&out.json(), "run_id").to_owned();
    let out = fx.ft(&["rerun", "last", "--json"]);
    assert_eq!(out.exit, 1, "rerun: {}", out.stdout);
    let env = out.json();
    assert_eq!(totals(&env), (0, 1, 0), "rerun must execute only test_fail");
    assert_rerun_scope(&env, &parent);

    // Fix the test; rerunning the original now passes with exit 7.
    fx.write(
        "test_math.py",
        "def test_add():\n    assert 1 + 1 == 2\n\ndef test_fail():\n    assert 1 + 1 == 2\n",
    );
    let out = fx.ft(&["rerun", &parent, "--json"]);
    assert_eq!(out.exit, 7, "fixed rerun pass must exit 7: {}", out.stdout);
    let env = out.json();
    assert_eq!(totals(&env), (1, 0, 0));
    // --allow-unverified applies to rerun (eligible scope): exit 0,
    // JSON still verified:false.
    let out = fx.ft(&["rerun", &parent, "--json", "--allow-unverified"]);
    assert_eq!(out.exit, 0, "rerun allow-unverified: {}", out.stdout);
    let env = out.json();
    assert_eq!(env["status"]["verified"].as_bool(), Some(false));
    fx.cleanup();
}

#[test]
fn rerun_no_failures_is_usage() {
    let fx = Fixture::new("rerunnone");
    fx.write("pyproject.toml", "[project]\nname = \"x\"\n");
    fx.write("test_ok.py", "def test_ok():\n    assert True\n");
    let out = fx.ft(&["run", "--json"]);
    assert_eq!(out.exit, 0);
    let out = fx.ft(&["rerun", "last", "--json"]);
    assert_eq!(out.exit, 2, "rerun of passing run: {}", out.stdout);
    fx.cleanup();
}

const CARGO_LIB: &str = "\
#[test] fn t_pass() { assert_eq!(1, 1); }
#[test] fn t_fail() { assert_eq!(1, 2); }
#[test] fn t_pass2() { assert_eq!(2, 2); }
";

fn cargo_fixture(tag: &str) -> Fixture {
    let fx = Fixture::new(tag);
    fx.write(
        "Cargo.toml",
        "[package]\nname = \"smoke\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    fx.write("src/lib.rs", CARGO_LIB);
    fx
}

#[test]
fn rerun_cargo_exact_live() {
    let fx = cargo_fixture("reruncargo");
    let out = fx.ft(&["run", "--json", "--runner", "cargo"]);
    assert_eq!(out.exit, 1, "cargo run: {} {}", out.stdout, out.stderr);
    let parent = get_str(&out.json(), "run_id").to_owned();
    assert_eq!(totals(&out.json()), (2, 1, 0));
    let out = fx.ft(&["rerun", "last", "--json"]);
    assert_eq!(out.exit, 1, "cargo rerun: {}", out.stdout);
    let env = out.json();
    assert_eq!(totals(&env), (0, 1, 0), "cargo rerun exactness");
    assert_rerun_scope(&env, &parent);
    fx.cleanup();
}

#[test]
fn rerun_nextest_exact_live() {
    let probe = std::process::Command::new("cargo")
        .args(["nextest", "--version"])
        .output();
    let available = probe.is_ok_and(|o| o.status.success());
    if !available {
        eprintln!("SKIP rerun_nextest_exact_live: cargo-nextest not installed");
        return;
    }
    let fx = cargo_fixture("rerunnextest");
    let out = fx.ft(&["run", "--json", "--runner", "nextest"]);
    assert_eq!(out.exit, 1, "nextest run: {} {}", out.stdout, out.stderr);
    let parent = get_str(&out.json(), "run_id").to_owned();
    assert_eq!(totals(&out.json()), (2, 1, 0), "nextest run totals");
    let out = fx.ft(&["rerun", "last", "--json"]);
    assert_eq!(out.exit, 1, "nextest rerun: {}", out.stdout);
    let env = out.json();
    assert_eq!(totals(&env), (0, 1, 0), "nextest rerun exactness");
    assert_rerun_scope(&env, &parent);
    fx.cleanup();
}

#[test]
fn rerun_vitest_exact_live() {
    let fx = Fixture::new("rerunvitest");
    let template = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/projects/js-vitest/package.json");
    let Ok(pkg) = std::fs::read_to_string(&template) else {
        eprintln!("SKIP rerun_vitest_exact_live: fixture template missing");
        return;
    };
    fx.write("package.json", &pkg);
    fx.write(
        "tests/math.test.js",
        "import { describe, it, expect } from 'vitest'\ndescribe('math', () => {\n  it('adds', () => { expect(1 + 1).toBe(2) })\n  it('fails', () => { expect(1 + 1).toBe(3) })\n  it('adds2', () => { expect(2 + 2).toBe(4) })\n})\n",
    );
    let install = std::process::Command::new("npm")
        .args(["install", "--ignore-scripts", "--no-audit", "--no-fund"])
        .current_dir(&fx.dir)
        .output();
    let vitest_bin = fx.dir.join("node_modules/.bin/vitest");
    if !install.is_ok_and(|o| o.status.success()) || !vitest_bin.exists() {
        eprintln!("SKIP rerun_vitest_exact_live: vitest install unavailable");
        fx.cleanup();
        return;
    }
    let out = fx.ft(&["run", "--json", "--runner", "vitest"]);
    assert_eq!(out.exit, 1, "vitest run: {} {}", out.stdout, out.stderr);
    let parent = get_str(&out.json(), "run_id").to_owned();
    assert_eq!(totals(&out.json()), (2, 1, 0), "vitest run totals");
    let out = fx.ft(&["rerun", "last", "--json"]);
    assert_eq!(out.exit, 1, "vitest rerun: {}", out.stdout);
    let env = out.json();
    let (passed, failed, skipped) = totals(&env);
    assert_eq!(passed, 0, "vitest rerun must not execute passing tests");
    assert_eq!(
        failed, 1,
        "vitest rerun must execute exactly the failed test"
    );
    // Non-executed tests in the same file report as skipped by vitest.
    assert_eq!(skipped, 2, "vitest rerun skipped accounting");
    assert_rerun_scope(&env, &parent);
    fx.cleanup();
}

use std::path::Path;
