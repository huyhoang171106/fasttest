//! VAL-CORE-007 (false-green stop rule): a runner retry that hid a
//! failure must never verify. Driven end to end through the real
//! binary against the real captured nextest fixture
//! (`tests/fixtures/nextest/flaky/`, captured from cargo-nextest
//! 0.9.152 with `.config/nextest.toml` `retries = 1`): the child
//! exits 0 and `junit.xml` carries `<flakyFailure>`, so before the fix
//! `verify --json` reported `verdict: passed, verified: true` and
//! exit 0.
//!
//! The tests replay the captured nextest artifact through a fake
//! `cargo` on PATH: it copies `junit.xml` into the artifact path the
//! nextest adapter requested (parsed out of `--tool-config-file`) and
//! exits 0. That keeps the run hermetic and lets the *real* adapter,
//! parser, service, V1 derive and exit table run unchanged (the live
//! runner needs a full cargo build and a machine-dependent flake).

use std::path::{Path, PathBuf};

use super::common::{Fixture, get, get_bool, get_str};

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/nextest/flaky")
        .to_path_buf()
}

fn totals(env: &serde_json::Value) -> serde_json::Value {
    get(get(env, "data"), "totals").clone()
}

/// Rust project whose `.config/nextest.toml` sets `retries = 1`
/// (mirrors the captured fixture's project layout).
const PROJECT: [(&str, &str); 2] = [
    (
        "Cargo.toml",
        "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    ),
    ("src/lib.rs", "#[test]\nfn probe() {}\n"),
];

/// Fake `cargo` that answers nextest's plan and replays the captured
/// JUnit: it discovers the JUnit path from the generated tool-config
/// and copies the real captured artifact there, then exits 0 (exactly
/// what nextest did after its retry turned the failure into a pass).
const FAKE_CARGO: &str = r#"#!/usr/bin/env bash
set -eu
if [[ "${1:-}" != "nextest" ]]; then
  echo "fake cargo: only nextest is stubbed" >&2
  exit 96
fi
cfg=""
prev=""
for arg in "$@"; do
  case "$prev" in
    --tool-config-file|--tool-config-file=*)
      cfg="${arg#fasttest:}"
      ;;
  esac
  case "$arg" in
    --tool-config-file=*)
      cfg="${arg#--tool-config-file=}"
      cfg="${cfg#fasttest:}"
      ;;
  esac
  prev="$arg"
done
if [[ -z "$cfg" ]]; then
  echo "fake cargo: no tool config in $*" >&2
  exit 96
fi
junit="$(sed -n 's/^path = "\(.*\)"$/\1/p' "$cfg")"
cp "$FAKE_JUNIT_SRC" "$junit"
echo "     Summary [   0.009s] 3 tests run: 3 passed (1 flaky), 1 skipped" >&2
exit 0
"#;

fn flaky_fixture(tag: &str) -> (Fixture, std::ffi::OsString) {
    let src = fixture_dir().join("artifacts/junit.xml");
    assert!(
        src.is_file(),
        "captured nextest flaky JUnit missing at {} (run tests/fixtures/capture.sh)",
        src.display()
    );
    let fx = Fixture::new(tag);
    for (path, body) in PROJECT {
        fx.write(path, body);
    }
    fx.write(".config/nextest.toml", "[profile.default]\nretries = 1\n");
    let bin = fx
        .dir
        .parent()
        .map(|p| p.join("fakebin"))
        .unwrap_or_default();
    std::fs::create_dir_all(&bin).unwrap_or_else(|e| panic!("mkdir {}: {e}", bin.display()));
    let cargo = bin.join("cargo");
    std::fs::write(&cargo, FAKE_CARGO).unwrap_or_else(|e| panic!("write fake cargo: {e}"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut perms = std::fs::metadata(&cargo)
            .unwrap_or_else(|e| panic!("stat fake cargo: {e}"))
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&cargo, perms).unwrap_or_else(|e| panic!("chmod fake cargo: {e}"));
    }
    let mut path_var = bin.into_os_string();
    if let Some(existing) = std::env::var_os("PATH") {
        path_var.push(":");
        path_var.push(existing);
    }
    (fx, path_var)
}

fn run_flaky(fx: &Fixture, path_var: &std::ffi::OsStr, extra: &[&str]) -> super::common::Out {
    let src = fixture_dir().join("artifacts/junit.xml");
    let mut args = vec!["verify", "--state-dir"];
    let state = fx.state.to_string_lossy().into_owned();
    args.push(&state);
    args.extend_from_slice(&["--runner", "nextest", "--json"]);
    args.extend_from_slice(extra);
    let mut envs: Vec<(&str, &str)> = vec![(
        "FAKE_JUNIT_SRC",
        src.to_str().unwrap_or_else(|| panic!("utf8 fixture path")),
    )];
    let path_str = path_var.to_str().unwrap_or_else(|| panic!("utf8 PATH"));
    envs.push(("PATH", path_str));
    fx.run(&args, &fx.dir, &envs)
}

/// The reported false green: nextest `retries = 1` hid a failure and
/// `verify` exited 0 with `verified: true`. It must now be
/// `PassedWithFlaky` / `verified: false` / exit 1.
#[test]
fn nextest_retry_hidden_failure_is_never_verified() {
    let (fx, path_var) = flaky_fixture("flaky-green");
    let out = run_flaky(&fx, &path_var, &[]);
    assert_eq!(
        out.exit, 1,
        "a retry-hidden failure must exit 1 by default: {} {}",
        out.stdout, out.stderr
    );
    let env = out.json();
    let status = get(&env, "status");
    assert_eq!(
        get_str(status, "verdict"),
        "passed_with_flaky",
        "verdict: {}",
        out.stdout
    );
    assert!(
        !get_bool(status, "verified"),
        "a retry-hidden failure is never verified: {}",
        out.stdout
    );
    assert_eq!(get(status, "exit_code").as_u64(), Some(1));
    let t = totals(&env);
    assert_eq!(get(&t, "flaky").as_u64(), Some(1), "totals.flaky: {t}");
    assert_eq!(get(&t, "passed").as_u64(), Some(3), "retried test passes");
    assert_eq!(get(&t, "failed").as_u64(), Some(0));
    fx.cleanup();
}

/// The contract's 1/0/1 ladder: default 1, `--flaky pass` 0 (never
/// verified), `--flaky fail` 1.
#[test]
fn flaky_exit_ladder_pass_and_fail() {
    let (fx, path_var) = flaky_fixture("flaky-ladder");

    let pass = run_flaky(&fx, &path_var, &["--flaky", "pass"]);
    assert_eq!(
        pass.exit, 0,
        "--flaky pass must opt out of exit 1: {} {}",
        pass.stdout, pass.stderr
    );
    let env = pass.json();
    assert_eq!(get_str(get(&env, "status"), "verdict"), "passed_with_flaky");
    assert!(
        !get_bool(get(&env, "status"), "verified"),
        "--flaky pass never verifies: {}",
        pass.stdout
    );
    assert_eq!(get(&env, "status")["exit_code"].as_u64(), Some(0));

    let fail = run_flaky(&fx, &path_var, &["--flaky", "fail"]);
    assert_eq!(fail.exit, 1, "--flaky fail keeps exit 1: {}", fail.stdout);
    assert_eq!(
        get_str(get(&fail.json(), "status"), "verdict"),
        "passed_with_flaky"
    );

    // The two modifiers must not be byte-identical (the pre-fix bug).
    assert_ne!(pass.stdout, fail.stdout, "--flaky pass/fail differ");
    fx.cleanup();
}
