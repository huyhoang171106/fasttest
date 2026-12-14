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

/// Regression: a passing rerun wrote its narrowed pass into the
/// hermetic cache under the full run's key (the rerun selection is
/// not in the key), so the next full `run` replayed "1 passed" as a
/// verified exit 0 while the suite has 2 tests. Only `run` caches
/// (ADR-034).
#[test]
fn rerun_pass_is_not_replayed_as_full_run() {
    let fx = super::common::run_pytest_fixture("rerunnocache");
    let out = fx.ft(&["run", "--json"]);
    assert_eq!(out.exit, 1);
    fx.write(
        "test_math.py",
        "def test_add():\n    assert 1 + 1 == 2\n\ndef test_fail():\n    assert 1 + 1 == 2\n",
    );
    let out = fx.ft(&["rerun", "last", "--json"]);
    assert_eq!(out.exit, 7, "rerun: {}", out.stdout);
    let rerun_id = get_str(&out.json(), "run_id").to_owned();
    let out = fx.ft(&["run", "--json"]);
    assert_eq!(out.exit, 0, "full run: {}", out.stdout);
    let env = out.json();
    assert_ne!(
        get_str(&env, "run_id"),
        rerun_id,
        "full run replayed the rerun"
    );
    assert_eq!(
        totals(&env),
        (2, 0, 0),
        "full run must cover the whole suite"
    );
    fx.cleanup();
}

/// VAL-ADAPT1-004/011 regression (scrutiny round 1): same-name
/// parametrized tests in two classes (`test_check[bad]` in both)
/// keep distinct TestIds, so one rerun executes exactly the two
/// bad cases (one per class) and its stored argv names both
/// node ids. Before the suite-equality fix both identities
/// collapsed to the last class and rerun ran only that one.
#[test]
fn rerun_pytest_two_class_same_name_live() {
    let fx = Fixture::new("reruntwoclass");
    fx.write(
        "pyproject.toml",
        "[project]\nname = \"contract\"\nversion = \"0.1.0\"\n",
    );
    fx.write(
        "test_two_class.py",
        "import pytest\n\n\n\
         class TestAlpha:\n    \
         @pytest.mark.parametrize(\"x\", [1, \"bad\"])\n    \
         def test_check(self, x):\n        \
         assert x != \"bad\"\n\n\n\
         class TestBeta:\n    \
         @pytest.mark.parametrize(\"x\", [1, \"bad\"])\n    \
         def test_check(self, x):\n        \
         assert x != \"bad\", \"beta bad\"\n\n\n\
         def test_plain():\n    \
         assert True\n",
    );
    let out = fx.ft(&["run", "--json"]);
    assert_eq!(out.exit, 1, "initial run: {}", out.stdout);
    let parent = get_str(&out.json(), "run_id").to_owned();
    assert_eq!(
        totals(&out.json()),
        (3, 2, 0),
        "initial run: 1x[1] pass per class + plain pass, [bad] fail per class"
    );
    let out = fx.ft(&["rerun", "last", "--json"]);
    assert_eq!(out.exit, 1, "rerun: {}", out.stdout);
    let env = out.json();
    assert_eq!(
        totals(&env),
        (0, 2, 0),
        "rerun must execute exactly TestAlpha::test_check[bad] and \
         TestBeta::test_check[bad], nothing passing"
    );
    assert_rerun_scope(&env, &parent);
    // Live argv check: the rerun run's stored meta.json argv must
    // name both classes' node ids (after `--`), and no passing case.
    let rerun_id = get_str(&env, "run_id").to_owned();
    let meta_path = fx.state.join("runs").join(&rerun_id).join("meta.json");
    let meta_text = std::fs::read_to_string(&meta_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", meta_path.display()));
    let meta: serde_json::Value =
        serde_json::from_str(&meta_text).unwrap_or_else(|e| panic!("parse meta.json: {e}"));
    let argv: Vec<String> = meta["argv"]
        .as_array()
        .unwrap_or_else(|| panic!("meta argv array"))
        .iter()
        .filter_map(serde_json::Value::as_str)
        .map(ToOwned::to_owned)
        .collect();
    assert!(
        argv.iter()
            .any(|a| a == "test_two_class.py::TestAlpha::test_check[bad]"),
        "rerun argv must target TestAlpha: {argv:?}"
    );
    assert!(
        argv.iter()
            .any(|a| a == "test_two_class.py::TestBeta::test_check[bad]"),
        "rerun argv must target TestBeta: {argv:?}"
    );
    assert!(
        !argv.iter().any(|a| a.contains("test_check[1]")),
        "rerun argv must not include passing params: {argv:?}"
    );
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

// ---------------------------------------------------------------------------
// Write-path redaction parity (scrutiny round 1, persistence
// invariants): a rerun is a write path, so it must apply the same
// write-time redaction inputs as `run` (config `[redact]`, incl.
// `FASTTEST_REDACT_*`) and merge the parent run's recorded secrets.

const PATTERN_ENV: &str = "FASTTEST_REDACT_EXTRA_PATTERNS";
const PATTERN: &str = "zzqr-[0-9]{4}";
const PATTERN_HIT: &str = "zzqr-7788";
const ALLOW_ENV: &str = "FASTTEST_REDACT_ENV_ALLOWLIST";

fn state_arg(fx: &Fixture) -> String {
    fx.state.to_string_lossy().into_owned()
}

fn meta_text(fx: &Fixture, run_id: &str) -> String {
    let path = fx.state.join("runs").join(run_id).join("meta.json");
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn meta_json(fx: &Fixture, run_id: &str) -> serde_json::Value {
    serde_json::from_str(&meta_text(fx, run_id)).unwrap_or_else(|e| panic!("parse meta: {e}"))
}

/// Every byte persisted in the store (DB pages + WAL included: the
/// rows must not carry the plaintext even before a checkpoint).
fn db_text(fx: &Fixture) -> String {
    let mut out = String::new();
    for name in ["state.db", "state.db-wal", "state.db-shm"] {
        if let Ok(bytes) = std::fs::read(fx.state.join(name)) {
            out.push_str(&String::from_utf8_lossy(&bytes));
        }
    }
    out
}

fn pattern_leak_fixture(tag: &str) -> Fixture {
    let fx = Fixture::new(tag);
    fx.write(
        "pyproject.toml",
        "[project]\nname = \"leak\"\nversion = \"0.1.0\"\n",
    );
    fx.write(
        "test_leak.py",
        "def test_leak():\n    \
         print('proof zzqr-7788')\n    \
         assert False, 'call sim failed with zzqr-7788'\n",
    );
    fx
}

/// Rerun with the configured extra pattern must store no plaintext
/// pattern hit: `meta.json` and `state.db` are the durable reindex
/// basis, and a reader in a later session (which no longer has
/// `FASTTEST_REDACT_EXTRA_PATTERNS`) cannot redact them. Before the
/// fix `run_rerun` built `RunRequest::new` and never set
/// `redact_patterns`, so the rerun stored the raw hits while the
/// producing `run` (same session) stored none.
#[test]
fn rerun_persists_redacted_pattern_hits() {
    let fx = pattern_leak_fixture("rerunpattern");
    let state = state_arg(&fx);
    let envs = [(PATTERN_ENV, PATTERN)];
    let produce = fx.run(
        &["run", "--json", "--state-dir", &state, "--runner", "pytest"],
        &fx.dir,
        &envs,
    );
    assert_eq!(produce.exit, 1, "producing run: {}", produce.stdout);
    let parent = get_str(&produce.json(), "run_id").to_owned();
    assert!(
        !meta_text(&fx, &parent).contains(PATTERN_HIT),
        "the run itself wrote redacted text (control)"
    );

    let rerun = fx.run(
        &["rerun", "last", "--json", "--state-dir", &state],
        &fx.dir,
        &envs,
    );
    assert_eq!(rerun.exit, 1, "rerun: {}", rerun.stdout);
    let rerun_id = get_str(&rerun.json(), "run_id").to_owned();
    assert!(!rerun.stdout.contains(PATTERN_HIT), "rerun envelope leaked");
    assert!(
        !meta_text(&fx, &rerun_id).contains(PATTERN_HIT),
        "rerun meta.json persisted the plaintext pattern hit"
    );
    assert!(
        !db_text(&fx).contains(PATTERN_HIT),
        "rerun state.db persisted the plaintext pattern hit"
    );

    // Read back from a later session that no longer has the
    // producing pattern: the stored text must already be redacted.
    let fail = fx.run_env(
        &["failures", &rerun_id, "--json", "--state-dir", &state],
        &fx.dir,
        &[],
        &[PATTERN_ENV],
    );
    assert_eq!(fail.exit, 0, "failures: {}", fail.stdout);
    assert!(
        !fail.stdout.contains(PATTERN_HIT),
        "failures from a scrubbed session leaked: {}",
        fail.stdout
    );
    let group_ref = get_str(&get(&fail.json(), "data")["groups"][0], "ref").to_owned();
    let det = fx.run_env(
        &["detail", &group_ref, "--json", "--state-dir", &state],
        &fx.dir,
        &[],
        &[PATTERN_ENV],
    );
    assert_eq!(det.exit, 0, "detail: {}", det.stdout);
    assert!(
        !det.stdout.contains(PATTERN_HIT),
        "detail from a scrubbed session leaked: {}",
        det.stdout
    );
    let raw = fx.run_env(
        &[
            "raw",
            &rerun_id,
            "--stream",
            "stdout",
            "--json",
            "--state-dir",
            &state,
        ],
        &fx.dir,
        &[],
        &[PATTERN_ENV],
    );
    assert_eq!(raw.exit, 0, "raw: {}", raw.stdout);
    assert!(
        !raw.stdout.contains(PATTERN_HIT),
        "raw from a scrubbed session leaked: {}",
        raw.stdout
    );
    fx.cleanup();
}

/// The parent run recorded its producing env secret; a rerun from a
/// session that no longer exports it must still redact (and record)
/// that value, so its stored text and later reads stay clean. Before
/// the fix `run_rerun` merged nothing, so the rerun persisted the
/// plaintext value the test prints.
#[test]
fn rerun_inherits_parent_secrets_from_a_scrubbed_session() {
    const VAR: &str = "MY_API_TOKEN";
    const SECRET: &str = "Xk9token_live_ABC12345";
    let fx = Fixture::new("reruninherit");
    fx.write(
        "pyproject.toml",
        "[project]\nname = \"leak\"\nversion = \"0.1.0\"\n",
    );
    // The value is in the source, so the test prints it even when the
    // rerun's own environment no longer exports the variable.
    fx.write(
        "test_secret.py",
        "def test_leak():\n    \
         token = 'Xk9token_live_ABC12345'\n    \
         print('using token', token)\n    \
         assert False, 'auth failed for token ' + token\n",
    );
    let state = state_arg(&fx);
    let produce = fx.run(
        &["run", "--json", "--state-dir", &state, "--runner", "pytest"],
        &fx.dir,
        &[(VAR, SECRET)],
    );
    assert_eq!(produce.exit, 1, "producing run: {}", produce.stdout);
    let parent = get_str(&produce.json(), "run_id").to_owned();
    assert!(!meta_text(&fx, &parent).contains(SECRET), "run leaked");

    // Rerun from a shell that no longer has the variable.
    let rerun = fx.run_env(
        &["rerun", "last", "--json", "--state-dir", &state],
        &fx.dir,
        &[],
        &[VAR],
    );
    assert_eq!(rerun.exit, 1, "rerun: {}", rerun.stdout);
    let rerun_id = get_str(&rerun.json(), "run_id").to_owned();
    assert!(
        !rerun.stdout.contains(SECRET),
        "rerun envelope leaked the inherited secret"
    );
    assert!(
        !meta_text(&fx, &rerun_id).contains(SECRET),
        "rerun meta.json persisted the inherited plaintext secret"
    );
    assert!(
        !db_text(&fx).contains(SECRET),
        "rerun state.db persisted the inherited plaintext secret"
    );
    // The rerun records the inherited values, so a still later
    // scrubbed session keeps redacting them.
    let fail = fx.run_env(
        &["failures", &rerun_id, "--json", "--state-dir", &state],
        &fx.dir,
        &[],
        &[VAR],
    );
    assert_eq!(fail.exit, 0, "failures: {}", fail.stdout);
    assert!(
        !fail.stdout.contains(SECRET),
        "failures from a scrubbed session leaked the inherited secret: {}",
        fail.stdout
    );
    let group_ref = get_str(&get(&fail.json(), "data")["groups"][0], "ref").to_owned();
    let det = fx.run_env(
        &["detail", &group_ref, "--json", "--state-dir", &state],
        &fx.dir,
        &[],
        &[VAR],
    );
    assert_eq!(det.exit, 0, "detail: {}", det.stdout);
    assert!(
        !det.stdout.contains(SECRET),
        "detail from a scrubbed session leaked the inherited secret: {}",
        det.stdout
    );
    let raw = fx.run_env(
        &[
            "raw",
            &rerun_id,
            "--stream",
            "stdout",
            "--json",
            "--state-dir",
            &state,
        ],
        &fx.dir,
        &[],
        &[VAR],
    );
    assert_eq!(raw.exit, 0, "raw: {}", raw.stdout);
    assert!(
        !raw.stdout.contains(SECRET),
        "raw from a scrubbed session leaked the inherited secret: {}",
        raw.stdout
    );
    fx.cleanup();
}

/// Rerun must keep `[redact] env_allowlist` semantics: a value the
/// producing `run` deliberately kept unredacted stays literal after
/// the rerun, and `env_fp` (which folds the allowlisted names) does
/// not change. Before the fix the rerun dropped the allowlist, so
/// `env_secrets` collected the token-named variable and replaced the
/// kept value with `[redacted]` — irreversible over-redaction — while
/// `env_fp` disagreed with the parent.
#[test]
fn rerun_preserves_env_allowlist_semantics() {
    const VAR: &str = "MY_API_TOKEN";
    const VALUE: &str = "Xk9token_live_ABC12345";
    let fx = Fixture::new("rerunallow");
    fx.write(
        "pyproject.toml",
        "[project]\nname = \"allow\"\nversion = \"0.1.0\"\n",
    );
    fx.write(
        "test_allow.py",
        "import os\n\n\
         def test_keep():\n    \
         assert False, 'build tag ' + os.environ.get('MY_API_TOKEN', '')\n",
    );
    let state = state_arg(&fx);
    let envs = [(ALLOW_ENV, VAR), (VAR, VALUE)];
    let produce = fx.run(
        &["run", "--json", "--state-dir", &state, "--runner", "pytest"],
        &fx.dir,
        &envs,
    );
    assert_eq!(produce.exit, 1, "producing run: {}", produce.stdout);
    let parent = get_str(&produce.json(), "run_id").to_owned();
    let parent_meta = meta_json(&fx, &parent);
    assert!(
        meta_text(&fx, &parent).contains(VALUE),
        "control: the allowlisted value is kept by run"
    );

    let rerun = fx.run(
        &["rerun", "last", "--json", "--state-dir", &state],
        &fx.dir,
        &envs,
    );
    assert_eq!(rerun.exit, 1, "rerun: {}", rerun.stdout);
    let rerun_id = get_str(&rerun.json(), "run_id").to_owned();
    assert!(
        meta_text(&fx, &rerun_id).contains(VALUE),
        "rerun over-redacted a value the allowlist keeps"
    );
    let rerun_meta = meta_json(&fx, &rerun_id);
    assert_eq!(
        parent_meta["env_fp"], rerun_meta["env_fp"],
        "the allowlist must keep env_fp stable across rerun"
    );
    fx.cleanup();
}
