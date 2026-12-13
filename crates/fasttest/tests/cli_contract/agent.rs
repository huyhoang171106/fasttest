//! Agent ergonomics (ADR-030): invocations coding agents guess on
//! the first try must work, and runner detection must not refuse a
//! plain vitest+typescript repo.

use super::common::{Fixture, get, get_str};

#[test]
fn natural_runner_invocations_are_run_aliases() {
    let fx = Fixture::new("agent-alias");
    fx.write("pyproject.toml", "[project]\nname = \"x\"\n");
    fx.write("test_ok.py", "def test_ok():\n    assert True\n");
    // Everything after the runner word belongs to the runner, so the
    // state dir comes from the environment here.
    let state = fx.state.to_string_lossy().into_owned();
    let env = [("FASTTEST_STATE_DIR", state.as_str())];
    for args in [
        vec!["pytest"],
        vec!["--quiet", "pytest"],
        vec!["run", "pytest", "-q"],
        vec!["run", "--json", "python3", "-m", "pytest"],
        vec!["verify", "pytest"],
    ] {
        let out = fx.run(&args, &fx.dir, &env);
        assert_eq!(out.exit, 0, "{args:?}: {} {}", out.stdout, out.stderr);
    }
    // ADR-031: an explicitly scoped pass exits 0, says the full
    // suite did not run, and never nudges toward a full-suite run.
    let out = fx.run(&["pytest", "-q", "test_ok.py"], &fx.dir, &env);
    assert_eq!(out.exit, 0, "{}", out.stdout);
    assert!(
        out.stdout
            .contains("status: scoped_pass (full suite not run)"),
        "{}",
        out.stdout
    );
    assert!(!out.stdout.contains("next: fasttest run"), "{}", out.stdout);
    fx.cleanup();
}

#[test]
fn vitest_with_typescript_is_not_ambiguous() {
    let fx = Fixture::new("agent-js");
    fx.write(
        "package.json",
        r#"{"scripts":{"test":"vitest run"},"devDependencies":{"vitest":"^4","typescript":"^5"}}"#,
    );
    let out = fx.ft(&["plan", "--json"]);
    assert_eq!(out.exit, 0, "{} {}", out.stdout, out.stderr);
    let env = out.json();
    assert_eq!(get_str(get(&env, "data"), "framework"), "vitest");

    // vitest+jest: scripts.test breaks the tie.
    fx.write(
        "package.json",
        r#"{"scripts":{"test":"jest"},"devDependencies":{"vitest":"^4","jest":"^29"}}"#,
    );
    let env = fx.ft(&["plan", "--json"]).json();
    assert_eq!(get_str(get(&env, "data"), "framework"), "jest");
    fx.cleanup();
}

/// Round-1 A/B defect: `fasttest python3 -m unittest ...` in a pytest
/// repo ran `pytest python3 -m unittest ...`. A program no adapter
/// parses must run as given (wrap), not as root-runner arguments.
#[test]
fn unknown_explicit_program_runs_as_given() {
    let fx = Fixture::new("agent-unittest");
    fx.write("pyproject.toml", "[project]\nname = \"x\"\n");
    fx.write(
        "test_u.py",
        "import unittest\nclass T(unittest.TestCase):\n    def test_x(self):\n        self.assertEqual(1, 2)\n",
    );
    let state = fx.state.to_string_lossy().into_owned();
    let env = [("FASTTEST_STATE_DIR", state.as_str())];
    for args in [
        vec!["python3", "-m", "unittest", "test_u"],
        vec!["run", "--", "python3", "-m", "unittest", "test_u"],
    ] {
        let out = fx.run(&args, &fx.dir, &env);
        let text = format!("{} {}", out.stdout, out.stderr);
        assert!(!text.contains("junitxml"), "{args:?} ran pytest: {text}");
        assert_eq!(out.exit, 1, "{args:?}: failing unittest must fail: {text}");
    }
    fx.cleanup();
}

/// Round-1 A/B defect: plain `cargo test` stops at the first failing
/// test binary, so a second bug stayed hidden until the first was
/// fixed. A full cargo run reports every failing binary at once.
#[test]
fn cargo_full_run_reports_every_failing_test_binary() {
    if std::process::Command::new("cargo")
        .arg("--version")
        .output()
        .map_or(true, |o| !o.status.success())
    {
        eprintln!("skip: cargo unavailable");
        return;
    }
    let fx = Fixture::new("agent-cargo-nff");
    fx.write(
        "Cargo.toml",
        "[package]\nname = \"nff\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
    );
    fx.write("src/lib.rs", "pub fn one() -> i32 { 1 }\n");
    fx.write(
        "tests/a.rs",
        "#[test]\nfn a_fails() { assert_eq!(nff::one(), 2, \"first binary\"); }\n",
    );
    fx.write(
        "tests/b.rs",
        "#[test]\nfn b_fails() { assert_eq!(nff::one(), 3, \"second binary\"); }\n",
    );
    let state = fx.state.to_string_lossy().into_owned();
    let target = fx.dir.join("target").to_string_lossy().into_owned();
    let out = fx.run(
        &["run", "--state-dir", &state, "--runner", "cargo"],
        &fx.dir,
        &[("CARGO_TARGET_DIR", target.as_str())],
    );
    assert_eq!(out.exit, 1, "{} {}", out.stdout, out.stderr);
    assert!(out.stdout.contains("tests/a.rs"), "{}", out.stdout);
    assert!(out.stdout.contains("tests/b.rs"), "{}", out.stdout);
    fx.cleanup();
}

/// Round-1 A/B: `spawn_failed` said only "No such file or directory".
#[test]
fn spawn_failure_names_the_missing_program() {
    let fx = Fixture::new("agent-spawn");
    fx.write("pyproject.toml", "[project]\nname = \"x\"\n");
    let state = fx.state.to_string_lossy().into_owned();
    fx.write("empty-path/.keep", "");
    let empty = fx.dir.join("empty-path").to_string_lossy().into_owned();
    let env = [
        ("FASTTEST_STATE_DIR", state.as_str()),
        ("PATH", empty.as_str()),
    ];
    let out = fx.run(&["run", "--", "pytest", "-q"], &fx.dir, &env);
    let text = format!("{} {}", out.stdout, out.stderr);
    assert_eq!(out.exit, 3, "{text}");
    assert!(text.contains("`pytest`"), "{text}");
    fx.cleanup();
}
