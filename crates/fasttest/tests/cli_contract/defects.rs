//! E2E defect regressions reported by the core-engine verification
//! round (VAL-DISTILL-006, VAL-DISTILL-011, VAL-DISTILL-012,
//! VAL-CORE-005, VAL-CORE-010). Every test here fails on the pre-fix
//! binary and passes after the fix; all of them drive the real
//! `CARGO_BIN_EXE_fasttest` through its public CLI and JSON contract.

use super::common::{Fixture, Out, get, get_bool, get_str, get_u64};

fn groups(env: &serde_json::Value) -> &Vec<serde_json::Value> {
    get(get(env, "data"), "groups")
        .as_array()
        .unwrap_or_else(|| panic!("groups array in {env}"))
}

/// `site -> new` for every group of a run/failures envelope.
fn new_by_site(env: &serde_json::Value) -> Vec<(String, bool)> {
    groups(env)
        .iter()
        .map(|g| (get_str(g, "site").to_owned(), get_bool(g, "new")))
        .collect()
}

fn only_group(env: &serde_json::Value) -> &serde_json::Value {
    let g = groups(env);
    assert_eq!(g.len(), 1, "expected exactly one group: {env}");
    &g[0]
}

const ALPHA: &str = "\
def test_alpha():
    assert 1 + 1 == 3, \"alpha broke\"
";

const ALPHA_AND_GAMMA: &str = "\
def test_alpha():
    assert 1 + 1 == 3, \"alpha broke\"

def test_gamma():
    assert 2 + 2 == 5, \"gamma broke\"
";

fn pytest_project(tag: &str, body: &str) -> Fixture {
    let fx = Fixture::new(tag);
    fx.write(
        "pyproject.toml",
        "[project]\nname = \"defects\"\nversion = \"0.1.0\"\n",
    );
    fx.write("test_n.py", body);
    fx
}

/// VAL-DISTILL-006 (blocking): the `new` flag.
///
/// Before the fix `failures` computed `is_new` as
/// `seen_fp_stable_before(..)` without negating it, so its answer was
/// the exact inverse of `summary`; the first-ever run reported
/// `new: false` on both surfaces; and `detail` had no `new` key at
/// all. The flag must now be correct and identical on all three.
#[test]
fn new_flag_agrees_across_summary_failures_detail() {
    let fx = pytest_project("newflag", ALPHA);

    // Run 1: the very first observation is always new.
    let out = fx.ft(&["run", "--json"]);
    assert_eq!(out.exit, 1, "run 1: {} {}", out.stdout, out.stderr);
    let summary = out.json();
    let run1 = new_by_site(&summary);
    assert_eq!(run1.len(), 1, "one group in run 1: {summary}");
    assert!(
        run1[0].1,
        "first-ever run must report new=true, got {run1:?}"
    );

    let out = fx.ft(&["failures", "last", "--json"]);
    assert_eq!(out.exit, 0, "failures after run 1: {}", out.stdout);
    let fails1 = out.json();
    assert_eq!(
        new_by_site(&fails1),
        run1,
        "failures must agree with summary (pre-fix it was inverted)"
    );
    let ref1 = get_str(only_group(&fails1), "ref").to_owned();

    let out = fx.ft(&["detail", &ref1, "--json"]);
    assert_eq!(out.exit, 0, "detail: {}", out.stdout);
    let detail1 = out.json();
    let data1 = get(&detail1, "data");
    assert!(
        data1.get("new").is_some(),
        "detail must carry the new flag (pre-fix it was absent): {detail1}"
    );
    assert!(
        get_bool(data1, "new"),
        "detail must agree with summary for the first observation: {detail1}"
    );

    // Run 2: alpha is a repeat, gamma is new.
    fx.write("test_n.py", ALPHA_AND_GAMMA);
    let out = fx.ft(&["run", "--json"]);
    assert_eq!(out.exit, 1, "run 2: {} {}", out.stdout, out.stderr);
    let summary = out.json();
    let run2 = new_by_site(&summary);
    assert_eq!(run2.len(), 2, "two groups in run 2: {summary}");
    let alpha_site = run2
        .iter()
        .find(|(site, _)| site.ends_with(":2"))
        .map(|(site, _)| site.clone())
        .unwrap_or_else(|| panic!("alpha group (line 2, crash site) missing: {run2:?}"));
    let gamma_site = run2
        .iter()
        .find(|(site, _)| site.ends_with(":5"))
        .map(|(site, _)| site.clone())
        .unwrap_or_else(|| panic!("gamma group (line 5, crash site) missing: {run2:?}"));
    let alpha_new = run2.iter().find(|(s, _)| *s == alpha_site).map(|(_, n)| *n);
    let gamma_new = run2.iter().find(|(s, _)| *s == gamma_site).map(|(_, n)| *n);
    assert_eq!(
        alpha_new,
        Some(false),
        "repeat failure is not new: {run2:?}"
    );
    assert_eq!(gamma_new, Some(true), "fresh failure is new: {run2:?}");

    let out = fx.ft(&["failures", "last", "--json"]);
    assert_eq!(out.exit, 0, "failures after run 2: {}", out.stdout);
    let fails2 = out.json();
    assert_eq!(
        new_by_site(&fails2),
        run2,
        "failures must agree with summary in run 2 (pre-fix: exactly inverted)"
    );

    for g in groups(&fails2) {
        let site = get_str(g, "site").to_owned();
        let want = site != alpha_site;
        let reference = get_str(g, "ref").to_owned();
        let out = fx.ft(&["detail", &reference, "--json"]);
        assert_eq!(out.exit, 0, "detail {reference}: {}", out.stdout);
        assert_eq!(
            get_bool(get(&out.json(), "data"), "new"),
            want,
            "detail new flag disagrees with the summary for {site}"
        );
    }
    fx.cleanup();
}

/// VAL-DISTILL-011 (blocking): a source file deleted between the run
/// and the `detail` read still reported `changed_since_run: false`
/// because the snippet comparator swallowed the `(stored, missing)`
/// case. A vanished file is the strongest possible change.
#[test]
fn deleted_source_reports_changed_since_run() {
    let fx = pytest_project("deleted", ALPHA);
    let out = fx.ft(&["run", "--json"]);
    assert_eq!(out.exit, 1, "run: {} {}", out.stdout, out.stderr);
    let out = fx.ft(&["failures", "last", "--json"]);
    assert_eq!(out.exit, 0, "failures: {}", out.stdout);
    let reference = get_str(only_group(&out.json()), "ref").to_owned();

    let out = fx.ft(&["detail", &reference, "--json"]);
    assert_eq!(out.exit, 0, "detail before delete: {}", out.stdout);
    let before = out.json();
    assert!(
        !get_bool(get(get(&before, "data"), "snippet"), "changed_since_run"),
        "unmodified source must not report a change: {before}"
    );
    let stored = get(get(&before, "data"), "snippet")
        .get("lines")
        .and_then(|l| l.as_array())
        .map(|l| l.len())
        .unwrap_or(0);
    assert!(stored > 0, "stored snippet lines expected: {before}");

    std::fs::remove_file(fx.dir.join("test_n.py"))
        .unwrap_or_else(|e| panic!("remove test_n.py: {e}"));

    let out = fx.ft(&["detail", &reference, "--json"]);
    assert_eq!(out.exit, 0, "detail after delete: {}", out.stdout);
    let after = out.json();
    assert!(
        get_bool(get(get(&after, "data"), "snippet"), "changed_since_run"),
        "a deleted source file must report changed_since_run=true (pre-fix: false): {after}"
    );
    fx.cleanup();
}

/// VAL-CORE-010 / VAL-DISTILL-012 (blocking): two frameless crashes
/// from different packages merged into a single group whose site was
/// `":0"` with an empty `site_file`, because the package-scope
/// fallback was not applied before fingerprinting.
///
/// Replays the real captured nextest run
/// (`tests/fixtures/nextest/frameless-crash/`, cargo-nextest 0.9.152,
/// a 2-crate workspace where each crate's `tests::boom` aborts) through
/// a fake `cargo` on PATH, so the real adapter, JUnit parser, service,
/// grouping and fingerprint code run unchanged.
#[test]
fn frameless_crashes_stay_distinct_groups_per_package() {
    let (fx, path_var) = frame_fixture("frameless");
    let state = fx.state.to_string_lossy().into_owned();
    let path_str = path_var.to_str().unwrap_or_else(|| panic!("utf8 PATH"));
    let src = frame_fixture_dir().join("artifacts/junit.xml");
    let src_str = src.to_str().unwrap_or_else(|| panic!("utf8 fixture path"));
    let stderr_src = frame_fixture_dir().join("raw.stderr");
    let stderr_str = stderr_src
        .to_str()
        .unwrap_or_else(|| panic!("utf8 fixture path"));
    let out = fx.run(
        &[
            "run",
            "--state-dir",
            &state,
            "--runner",
            "nextest",
            "--json",
        ],
        &fx.dir,
        &[
            ("PATH", path_str),
            ("FAKE_JUNIT_SRC", src_str),
            ("FAKE_STDERR_SRC", stderr_str),
        ],
    );
    assert_eq!(out.exit, 1, "frameless run: {} {}", out.stdout, out.stderr);
    let env = out.json();
    let totals = get(get(&env, "data"), "totals");
    assert_eq!(get_u64(totals, "failed"), 2, "two aborts: {env}");
    assert_eq!(get_u64(totals, "passed"), 2, "two passes: {env}");

    let g = groups(&env);
    assert_eq!(
        g.len(),
        2,
        "crashes from two packages must not merge into one group (pre-fix: 1): {env}"
    );
    let mut sites: Vec<String> = Vec::new();
    let mut refs: Vec<String> = Vec::new();
    for group in g {
        let site = get_str(group, "site");
        let (file, line) = site
            .rsplit_once(':')
            .unwrap_or_else(|| panic!("site has no line: {site}"));
        assert!(
            !file.is_empty(),
            "rendered site file must never be empty (pre-fix: \":0\"): {site}"
        );
        assert_ne!(line, "", "site line must be present: {site}");
        sites.push(file.to_owned());
        refs.push(get_str(group, "ref").to_owned());
        assert_eq!(get_u64(group, "count"), 1, "one crash per group: {group}");
        let tests = get(group, "tests")
            .as_array()
            .unwrap_or_else(|| panic!("tests array: {group}"));
        assert_eq!(tests.len(), 1, "each group holds one test: {group}");
    }
    sites.sort();
    assert_eq!(
        sites,
        vec!["crate-a".to_owned(), "crate-b".to_owned()],
        "each package's crash keeps its own site"
    );
    refs.sort();
    refs.dedup();
    assert_eq!(refs.len(), 2, "distinct fp_strict per package");

    // The stored fingerprint inputs must carry the same non-empty site
    // (that is what keeps the two groups apart).
    let out = fx.ft(&["failures", "last", "--json"]);
    assert_eq!(out.exit, 0, "failures: {}", out.stdout);
    for group in groups(&out.json()) {
        let reference = get_str(group, "ref").to_owned();
        let out = fx.ft(&["detail", &reference, "--json"]);
        assert_eq!(out.exit, 0, "detail {reference}: {}", out.stdout);
        let inputs = get(get(&out.json(), "data"), "fingerprint_inputs").clone();
        let site_file = get_str(&inputs, "site_file");
        assert!(
            !site_file.is_empty(),
            "fingerprint_inputs.site_file must be non-empty: {inputs}"
        );
    }
    fx.cleanup();
}

fn frame_fixture_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/nextest/frameless-crash")
        .to_path_buf()
}

/// Fake `cargo` that answers nextest's plan by copying the captured
/// JUnit into the artifact path parsed out of `--tool-config-file`,
/// replaying the captured stderr, and exiting 100 (nextest's
/// test-failure code).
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
    --tool-config-file) cfg="$arg" ;;
  esac
  case "$arg" in
    --tool-config-file=*) cfg="${arg#--tool-config-file=}" ;;
  esac
  prev="$arg"
done
cfg="${cfg#fasttest:}"
if [[ -z "$cfg" ]]; then
  echo "fake cargo: no tool config in $*" >&2
  exit 96
fi
junit="$(sed -n 's/^path = "\(.*\)"$/\1/p' "$cfg")"
cp "$FAKE_JUNIT_SRC" "$junit"
cat "$FAKE_STDERR_SRC" >&2
exit 100
"#;

fn frame_fixture(tag: &str) -> (Fixture, std::ffi::OsString) {
    let dir = frame_fixture_dir();
    assert!(
        dir.join("artifacts/junit.xml").is_file(),
        "captured nextest frameless-crash JUnit missing at {} (run tests/fixtures/capture.sh)",
        dir.display()
    );
    let fx = Fixture::new(tag);
    fx.write(
        "Cargo.toml",
        "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    fx.write("src/lib.rs", "#[test]\nfn probe() {}\n");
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

/// Write an executable script into the fixture and return its path.
fn write_exe(fx: &Fixture, rel: &str, body: &str) -> std::path::PathBuf {
    fx.write(rel, body);
    let path = fx.dir.join(rel);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut perms = std::fs::metadata(&path)
            .unwrap_or_else(|e| panic!("stat {rel}: {e}"))
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).unwrap_or_else(|e| panic!("chmod {rel}: {e}"));
    }
    path
}

/// VAL-CORE-005 (blocking at the mission level): a run that exits
/// non-zero without producing a single parsed failure must still
/// yield an addressable group, for *every* runner. Before the fix
/// `synthesize_contradictions` was only wired into cargo/junit_fw/
/// jest/eslint/ruff/go/dotnet, so pytest/vitest/tsc/generic exited 1
/// with `groups_total: 0` — a failure with nothing to look at.
#[test]
fn contradiction_group_for_every_runner() {
    let fx = Fixture::new("contradiction");
    fx.write(
        "pyproject.toml",
        "[project]\nname = \"defects\"\nversion = \"0.1.0\"\n",
    );
    // pytest that dies before writing a single test result.
    write_exe(
        &fx,
        "bin/pytest",
        "#!/bin/sh\necho 'INTERNALERROR> fatal: collection aborted' >&2\nexit 1\n",
    );
    // Fixture-local node binaries (never bare npx, ADR-005/021).
    write_exe(
        &fx,
        "node_modules/.bin/vitest",
        "#!/bin/sh\necho 'vitest: failed to start worker pool' >&2\nexit 1\n",
    );
    write_exe(
        &fx,
        "node_modules/.bin/tsc",
        "#!/bin/sh\necho 'tsc: proxy returned 502' >&2\nexit 2\n",
    );
    let path_env = format!(
        "{}:{}",
        fx.dir.join("bin").display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let run = |args: &[&str]| -> Out {
        let state = fx.state.to_string_lossy().into_owned();
        let mut full: Vec<&str> = vec![args[0], "--state-dir", &state];
        full.extend(args[1..].iter().copied());
        fx.run(&full, &fx.dir, &[("PATH", &path_env)])
    };

    // (label, argv, expected origin, expected kind, expected error_type)
    let cases: Vec<(&str, Vec<&str>, &str, &str, &str)> = vec![
        (
            "pytest",
            vec!["run", "--json", "--runner", "pytest"],
            "harness",
            "parse_error",
            "nonzero_exit_without_parsed_failures",
        ),
        (
            "vitest",
            vec!["run", "--json", "--runner", "vitest"],
            "harness",
            "parse_error",
            "nonzero_exit_without_parsed_failures",
        ),
        (
            "tsc",
            vec!["run", "--json", "--runner", "tsc"],
            "harness",
            "parse_error",
            "nonzero_exit_without_parsed_failures",
        ),
        (
            "generic",
            vec![
                "wrap",
                "--json",
                "--",
                "sh",
                "-c",
                "echo 'boom: unreachable host' >&2; exit 3",
            ],
            "harness",
            "parse_error",
            "nonzero_exit_without_parsed_failures",
        ),
    ];
    for (label, argv, origin, kind, error_type) in cases {
        let out = run(&argv);
        assert_eq!(
            out.exit, 1,
            "{label} must exit 1: {} {}",
            out.stdout, out.stderr
        );
        let env = out.json();
        let total = get_u64(get(&env, "data"), "groups_total");
        assert!(
            total >= 1,
            "{label}: a non-zero exit with no parsed failure must still \
             produce a group (pre-fix: groups_total=0): {env}"
        );
        let group = groups(&env)
            .iter()
            .find(|g| g["error_type"].as_str() == Some(error_type))
            .unwrap_or_else(|| panic!("{label}: no {error_type} group in {env}"));
        assert_eq!(get_str(group, "origin"), origin, "{label}: {group}");
        assert_eq!(get_str(group, "kind"), kind, "{label}: {group}");
        let site = get_str(group, "site");
        assert!(
            !site.starts_with(':'),
            "{label}: synthesized group must have a non-empty site: {site}"
        );
        let message = get_str(group, "message");
        assert!(
            message.contains("nonzero exit"),
            "{label}: message must explain the contradiction: {message}"
        );
        // The group is addressable: failures/detail can round-trip it.
        let out = run(&["failures", "last", "--json"]);
        assert_eq!(out.exit, 0, "{label}: failures: {}", out.stdout);
        let reference = get_str(
            groups(&out.json())
                .iter()
                .find(|g| g["error_type"].as_str() == Some(error_type))
                .unwrap_or_else(|| panic!("{label}: group missing from failures")),
            "ref",
        )
        .to_owned();
        let out = run(&["detail", &reference, "--json"]);
        assert_eq!(out.exit, 0, "{label}: detail: {}", out.stdout);
    }

    // A signal kill fasttest did not send is a crash group too.
    #[cfg(unix)]
    {
        let out = run(&["wrap", "--json", "--", "sh", "-c", "kill -SEGV $$"]);
        assert_eq!(out.exit, 1, "signal kill must exit 1: {}", out.stdout);
        let env = out.json();
        assert!(
            get_u64(get(&env, "data"), "groups_total") >= 1,
            "an unsent-signal kill must produce a group (pre-fix: 0): {env}"
        );
        let group = groups(&env)
            .iter()
            .find(|g| g["error_type"].as_str() == Some("crash"))
            .unwrap_or_else(|| panic!("no crash group in {env}"));
        assert_eq!(get_str(group, "origin"), "crash", "{group}");
        assert!(
            get_str(group, "message").contains("possible OOM"),
            "crash group must mention the possible-OOM hint: {group}"
        );
    }
    fx.cleanup();
}

/// cluster_id golden: sibling parameterized cases are different
/// groups (distinct `ref`, as ADR-006 requires) but share one
/// `cluster_id`, because they share the DB cluster key. Before the
/// fix `cluster_id` was the first 12 hex of `fp_stable`, so the
/// siblings showed *different* ids while the store had them in the
/// same cluster.
#[test]
fn parametrized_siblings_share_cluster_id_and_keep_distinct_refs() {
    let fx = Fixture::new("clusterid");
    fx.write(
        "pyproject.toml",
        "[project]\nname = \"defects\"\nversion = \"0.1.0\"\n",
    );
    fx.write(
        "test_param.py",
        "import pytest\n\n\n@pytest.mark.parametrize(\"x\", [1, 2])\n\
         def test_param(x):\n    assert x == 0, f\"x={x}\"\n",
    );
    let out = fx.ft(&["run", "--json"]);
    assert_eq!(out.exit, 1, "parametrized run: {}", out.stdout);
    assert_two_siblings(&out.json(), "summary");

    let out = fx.ft(&["failures", "last", "--json"]);
    assert_eq!(out.exit, 0, "failures: {}", out.stdout);
    let fails = out.json();
    assert_two_siblings(&fails, "failures");

    // detail agrees with the cluster and lists the sibling ref.
    let reference = get_str(&groups(&fails)[0], "ref").to_owned();
    let cluster = get_str(&groups(&fails)[0], "cluster_id").to_owned();
    let out = fx.ft(&["detail", &reference, "--json"]);
    assert_eq!(out.exit, 0, "detail: {}", out.stdout);
    let data = get(&out.json(), "data").clone();
    assert_eq!(
        get_str(&data, "cluster_id"),
        cluster,
        "detail cluster_id must match the group view: {data}"
    );
    let siblings = get(&data, "cluster_siblings")
        .as_array()
        .unwrap_or_else(|| panic!("cluster_siblings array in {data}"));
    assert_eq!(siblings.len(), 1, "one sibling ref: {data}");
    assert_ne!(
        siblings[0].as_str(),
        Some(reference.as_str()),
        "the sibling list holds the *other* ref: {data}"
    );
    fx.cleanup();
}

fn assert_two_siblings(env: &serde_json::Value, surface: &str) {
    let g = groups(env);
    assert_eq!(g.len(), 2, "{surface}: two parametrized failures: {env}");
    let ids: Vec<&str> = g.iter().map(|x| get_str(x, "cluster_id")).collect();
    assert_eq!(
        ids[0], ids[1],
        "{surface}: sibling params share one cluster_id (pre-fix: fp_stable prefixes differ): {ids:?}"
    );
    assert!(
        !ids[0].is_empty(),
        "{surface}: cluster_id must be present and non-empty: {env}"
    );
    let refs: Vec<&str> = g.iter().map(|x| get_str(x, "ref")).collect();
    assert_ne!(
        refs[0], refs[1],
        "{surface}: siblings stay distinct groups with distinct refs: {refs:?}"
    );
    for x in g {
        assert_eq!(get_u64(x, "cluster_size"), 2, "{surface}: {x}");
    }
}
