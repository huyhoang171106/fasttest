//! Tier-2 adapter e2e tests (VAL-ADAPT2-002 stale artifacts,
//! VAL-ADAPT2-007 collision rules) driven through the real binary
//! with a fake `mvn` on PATH (hermetic: no JDK/Maven needed).

use super::common::{Fixture, get, get_str, get_u64};

const FRESH_XML: &str = "\
<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<testsuite name=\"com.example.CalcTest\" tests=\"2\" errors=\"0\" skipped=\"0\" failures=\"1\">\n\
  <testcase name=\"passes\" classname=\"com.example.CalcTest\" time=\"0.001\"/>\n\
  <testcase name=\"fails401\" classname=\"com.example.CalcTest\" time=\"0.002\">\n\
    <failure message=\"expected: &lt;200&gt; but was: &lt;401&gt;\" type=\"org.opentest4j.AssertionFailedError\">org.opentest4j.AssertionFailedError: expected: &lt;200&gt; but was: &lt;401&gt;\n\
\tat com.example.CalcTest.fails401(CalcTest.java:9)\n\
</failure>\n\
  </testcase>\n\
</testsuite>\n";

const STALE_XML: &str = "\
<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<testsuite name=\"com.example.CalcTest\" tests=\"3\" errors=\"0\" skipped=\"0\" failures=\"0\">\n\
  <testcase name=\"passes\" classname=\"com.example.CalcTest\" time=\"0.001\"/>\n\
  <testcase name=\"passesTwo\" classname=\"com.example.CalcTest\" time=\"0.001\"/>\n\
  <testcase name=\"passesThree\" classname=\"com.example.CalcTest\" time=\"0.001\"/>\n\
</testsuite>\n";

const FAKE_MVN: &str = r#"#!/bin/sh
case "$FAKE_MVN_MODE" in
  fail-no-touch)
    echo "[INFO] Running com.example.CalcTest"
    echo "[ERROR] com.example.CalcTest.fails401 -- Time elapsed: 0.01 s <<< FAILURE!"
    echo "[ERROR] Tests run: 2, Failures: 1, Errors: 0, Skipped: 0"
    echo "[INFO] BUILD FAILURE"
    exit 1
    ;;
  fresh-fail)
    mkdir -p target/surefire-reports
    cat > target/surefire-reports/TEST-com.example.CalcTest.xml <<'XML'
__FRESH_XML__
XML
    echo "[ERROR] Tests run: 2, Failures: 1, Errors: 0, Skipped: 0"
    exit 1
    ;;
  custom-dir)
    mkdir -p custom-reports
    cat > custom-reports/TEST-com.example.CalcTest.xml <<'XML'
__FRESH_XML__
XML
    echo "[ERROR] Tests run: 2, Failures: 1, Errors: 0, Skipped: 0"
    exit 1
    ;;
esac
echo "fake mvn: unknown mode" >&2
exit 2
"#;

fn fake_mvn_fixture(tag: &str) -> (Fixture, String) {
    let fx = Fixture::new(tag);
    let script = FAKE_MVN.replace("__FRESH_XML__", FRESH_XML.trim_end());
    fx.write("bin/mvn", &script);
    let mvn_path = fx.dir.join("bin/mvn");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&mvn_path)
            .unwrap_or_else(|e| panic!("stat fake mvn: {e}"))
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&mvn_path, perms)
            .unwrap_or_else(|e| panic!("chmod fake mvn: {e}"));
    }
    let path_env = format!(
        "{}:{}",
        fx.dir.join("bin").display(),
        std::env::var("PATH").unwrap_or_default()
    );
    (fx, path_env)
}

fn run_maven(fx: &Fixture, path_env: &str, mode: &str, extra: &[&str]) -> serde_json::Value {
    let mut args: Vec<String> = vec![
        "run".to_owned(),
        "--state-dir".to_owned(),
        fx.state.to_string_lossy().into_owned(),
        "--root".to_owned(),
        fx.dir.to_string_lossy().into_owned(),
        "--runner".to_owned(),
        "maven".to_owned(),
        "--json".to_owned(),
    ];
    if !extra.is_empty() {
        args.push("--".to_owned());
        args.extend(extra.iter().map(|s| (*s).to_owned()));
    }
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = fx.run(
        &refs,
        &fx.dir,
        &[("PATH", path_env), ("FAKE_MVN_MODE", mode)],
    );
    let value = out.json();
    assert_eq!(
        get_str(get(&value, "status"), "phase"),
        "done",
        "run must complete: {value}"
    );
    value
}

fn totals(v: &serde_json::Value) -> &serde_json::Value {
    get(get(v, "data"), "totals")
}

/// VAL-ADAPT2-002 (T10): a stale passing surefire report left by an
/// earlier run is rejected when the current run does not rewrite
/// it; the verdict follows the current run (text fallback), never
/// the stale artifact.
#[test]
fn stale_surefire_xml_rejected() {
    let (fx, path_env) = fake_mvn_fixture("tier2-stale");
    fx.write(
        "target/surefire-reports/TEST-com.example.CalcTest.xml",
        STALE_XML,
    );
    let v = run_maven(&fx, &path_env, "fail-no-touch", &[]);
    assert_eq!(get_str(get(&v, "status"), "verdict"), "failed", "{v}");
    assert_eq!(
        get_u64(totals(&v), "passed"),
        0,
        "stale passes must not count: {v}"
    );
    assert!(
        get_u64(totals(&v), "failed") >= 1,
        "current-run failure must surface: {v}"
    );
    fx.cleanup();
}

/// Control: a surefire report the current run actually writes IS
/// collected (freshness by change, not by location prejudice).
#[test]
fn fresh_surefire_xml_collected() {
    let (fx, path_env) = fake_mvn_fixture("tier2-fresh");
    let v = run_maven(&fx, &path_env, "fresh-fail", &[]);
    assert_eq!(get_str(get(&v, "status"), "verdict"), "failed", "{v}");
    assert_eq!(get_u64(totals(&v), "passed"), 1, "{v}");
    assert_eq!(get_u64(totals(&v), "failed"), 1, "{v}");
    fx.cleanup();
}

/// VAL-ADAPT2-007 (collision): a user `-Dsurefire.reportsDirectory`
/// inside the root is honored (discovered fresh) instead of being
/// overridden by default discovery.
#[test]
fn user_reports_directory_inside_root_honored() {
    let (fx, path_env) = fake_mvn_fixture("tier2-customdir");
    let v = run_maven(
        &fx,
        &path_env,
        "custom-dir",
        &["-Dsurefire.reportsDirectory=custom-reports"],
    );
    assert_eq!(get_str(get(&v, "status"), "verdict"), "failed", "{v}");
    assert_eq!(get_u64(totals(&v), "passed"), 1, "{v}");
    assert_eq!(get_u64(totals(&v), "failed"), 1, "{v}");
    fx.cleanup();
}
