//! Reporter plugin e2e tests (P5, ADR-017, VAL-PLUGIN-001..005):
//! driven through the real binary against live pytest/vitest/jest
//! projects in isolated state dirs. JS cases install fixture-local
//! (npm install inside the temp project; never bare npx) and skip
//! cleanly when the install is unavailable.

use super::common::{Fixture, Out, get, get_bool, get_str, get_u64};
use std::path::{Path, PathBuf};
use std::process::Command;

const STOCK_PY_PLUGIN: &str = include_str!("../../src/service/plugins/fasttest_reporter.py");

const MIXED_PY: &str = "\
import pytest\n\n\
def test_ok():\n    assert 1 + 1 == 2\n\n\
def test_bad():\n    assert \"a\".upper() == \"Z\", \"wrong letter\"\n\n\
@pytest.mark.skip(reason=\"later\")\ndef test_skip():\n    assert False\n";

fn ft_env(fx: &Fixture, args: &[&str], envs: &[(&str, &str)]) -> Out {
    let mut full: Vec<String> = Vec::new();
    if let Some((first, rest)) = args.split_first() {
        full.push((*first).to_owned());
        full.push("--state-dir".to_owned());
        full.push(fx.state.to_string_lossy().into_owned());
        full.extend(rest.iter().map(|s| (*s).to_owned()));
    }
    let refs: Vec<&str> = full.iter().map(String::as_str).collect();
    fx.run(&refs, &fx.dir, envs)
}

fn has_warning(env: &serde_json::Value, code: &str) -> bool {
    get(env, "warnings")
        .as_array()
        .is_some_and(|ws| ws.iter().any(|w| w["code"].as_str() == Some(code)))
}

fn totals(env: &serde_json::Value) -> serde_json::Value {
    get(get(env, "data"), "totals").clone()
}

fn xdg_clean(fx: &Fixture) -> (String, PathBuf) {
    let dir = fx.dir.join("xdg-empty");
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("mkdir xdg: {e}"));
    ("XDG_CONFIG_HOME".to_owned(), dir)
}

fn mixed_py_project(tag: &str) -> Fixture {
    let fx = Fixture::new(tag);
    fx.write(
        "pyproject.toml",
        "[project]\nname = \"plug\"\nversion = \"0.1.0\"\n",
    );
    fx.write("test_mixed.py", MIXED_PY);
    fx
}

/// VAL-PLUGIN-001 (plugin path): exact node ids, structured
/// evidence, no plugin_failed; rerun executes exactly the failed
/// id. A plugin pass is unverified (V1) and exits 7.
#[test]
fn pytest_plugin_run_and_rerun_exact_ids() {
    let fx = mixed_py_project("pluginrun");
    let (k, xdg) = xdg_clean(&fx);
    let out = ft_env(
        &fx,
        &["run", "--json", "--plugin", "--runner", "pytest"],
        &[(k.as_str(), xdg.to_str().unwrap_or_default())],
    );
    assert_eq!(out.exit, 1, "mixed plugin run: {}", out.stdout);
    let env = out.json();
    assert!(!get_bool(get(&env, "status"), "verified"));
    assert!(!has_warning(&env, "plugin_failed"), "{env}");
    let t = totals(&env);
    assert_eq!(get_u64(&t, "passed"), 1);
    assert_eq!(get_u64(&t, "failed"), 1);
    assert_eq!(get_u64(&t, "skipped"), 1);

    // Rerun of the plugin run executes exactly the failed test.
    let run_id = get_str(&env, "run_id").to_owned();
    let out = ft_env(
        &fx,
        &["rerun", "--json", &run_id],
        &[(k.as_str(), xdg.to_str().unwrap_or_default())],
    );
    assert_eq!(out.exit, 1, "rerun: {}", out.stdout);
    let env2 = out.json();
    let t2 = totals(&env2);
    assert_eq!(get_u64(&t2, "failed"), 1, "{env2}");
    assert_eq!(get_u64(&t2, "passed"), 0, "{env2}");
    fx.cleanup();
}

/// VAL-PLUGIN-001 (fallback): a plugin that loads but never
/// writes `hello` falls back to JUnit with identical
/// verdict/counts; a pass then verifies (no plugin evidence).
#[test]
fn pytest_plugin_missing_hello_falls_back_to_junit() {
    let fx = mixed_py_project("pluginnofallback");
    let (k, xdg) = xdg_clean(&fx);
    let x = xdg.to_str().unwrap_or_default().to_owned();
    // No-hello plugin variant in its own dir.
    let nohello = fx.dir.join("nohello");
    std::fs::create_dir_all(&nohello).unwrap_or_else(|e| panic!("mkdir: {e}"));
    let variant = STOCK_PY_PLUGIN.replace("\"type\": \"hello\"", "\"type\": \"xello\"");
    assert_ne!(variant, STOCK_PY_PLUGIN, "hello literal must exist");
    std::fs::write(nohello.join("fasttest_reporter.py"), variant)
        .unwrap_or_else(|e| panic!("write variant: {e}"));
    let arg = format!("--plugin={}", nohello.display());

    let plain = ft_env(
        &fx,
        &["run", "--json", "--runner", "pytest"],
        &[(k.as_str(), &x)],
    );
    let fallback = ft_env(
        &fx,
        &["run", "--json", &arg, "--runner", "pytest"],
        &[(k.as_str(), &x)],
    );
    assert_eq!(fallback.exit, plain.exit, "fallback: {}", fallback.stdout);
    assert_eq!(fallback.exit, 1);
    let (pe, fe) = (plain.json(), fallback.json());
    assert_eq!(totals(&fe), totals(&pe), "fallback totals must match plain");
    assert_eq!(
        get_str(get(&fe, "status"), "verdict"),
        get_str(get(&pe, "status"), "verdict")
    );
    assert!(!has_warning(&fe, "plugin_failed"), "{fe}");
    fx.cleanup();
}

/// VAL-PLUGIN-005 (retry): a plugin whose import raises is
/// attempted exactly once; fasttest retries once without it and
/// warns plugin_failed; the verdict comes from the clean retry.
#[test]
fn pytest_plugin_import_failure_retries_once() {
    let fx = Fixture::new("pluginretry");
    fx.write(
        "pyproject.toml",
        "[project]\nname = \"plug\"\nversion = \"0.1.0\"\n",
    );
    fx.write("test_ok.py", "def test_ok():\n    assert True\n");
    let (k, xdg) = xdg_clean(&fx);
    let x = xdg.to_str().unwrap_or_default().to_owned();
    let log = fx.dir.join("attempts.log");
    let broken_dir = fx.dir.join("brokenplug");
    std::fs::create_dir_all(&broken_dir).unwrap_or_else(|e| panic!("mkdir: {e}"));
    std::fs::write(
        broken_dir.join("fasttest_reporter.py"),
        format!(
            "open({:?}, \"a\").write(\"attempt\\n\")\nraise RuntimeError(\"boom on import\")\n",
            log.to_string_lossy()
        ),
    )
    .unwrap_or_else(|e| panic!("write broken plugin: {e}"));
    let arg = format!("--plugin={}", broken_dir.display());
    let out = ft_env(
        &fx,
        &["run", "--json", &arg, "--runner", "pytest"],
        &[(k.as_str(), &x)],
    );
    assert_eq!(out.exit, 0, "retry run: {}", out.stdout);
    let env = out.json();
    assert!(get_bool(get(&env, "status"), "verified"), "{env}");
    assert!(has_warning(&env, "plugin_failed"), "{env}");
    let attempts = std::fs::read_to_string(&log).unwrap_or_default();
    assert_eq!(
        attempts.lines().count(),
        1,
        "exactly one attempt: {attempts:?}"
    );
    fx.cleanup();
}

/// VAL-PLUGIN-004/005: a repo module named `fasttest_reporter`
/// wins over the appended plugin dir (python -m pytest puts cwd
/// first); `verify` never loads any plugin (zero attempts).
#[test]
fn pytest_repo_module_wins_and_verify_never_loads() {
    if Command::new("python3").arg("--version").output().is_err() {
        return; // python3 is the probe interpreter; skip if absent
    }
    let fx = Fixture::new("pluginshadow");
    fx.write(
        "pyproject.toml",
        "[project]\nname = \"plug\"\nversion = \"0.1.0\"\n",
    );
    fx.write("test_ok.py", "def test_ok():\n    assert True\n");
    let (k, xdg) = xdg_clean(&fx);
    let x = xdg.to_str().unwrap_or_default().to_owned();
    let log = fx.dir.join("repo-attempts.log");
    fx.write(
        "fasttest_reporter.py",
        &format!(
            "open({:?}, \"a\").write(\"repo-plugin\\n\")\nraise RuntimeError(\"repo plugin breaks\")\n",
            log.to_string_lossy()
        ),
    );

    // verify: suite runs unmodified, plugin never attempted.
    let out = ft_env(
        &fx,
        &[
            "verify", "--json", "--runner", "pytest", "--", "python3", "-m", "pytest",
        ],
        &[(k.as_str(), &x)],
    );
    assert_eq!(out.exit, 0, "verify: {}", out.stdout);
    assert!(get_bool(get(&out.json(), "status"), "verified"));
    assert!(!log.exists(), "verify must never load the plugin");

    // run --plugin: repo module wins (appended PYTHONPATH cannot
    // shadow cwd under `python3 -m pytest`), import fails, retry
    // without the plugin succeeds with plugin_failed.
    let out = ft_env(
        &fx,
        &[
            "run", "--json", "--plugin", "--runner", "pytest", "--", "python3", "-m", "pytest",
        ],
        &[(k.as_str(), &x)],
    );
    assert_eq!(out.exit, 0, "shadow run: {}", out.stdout);
    let env = out.json();
    assert!(has_warning(&env, "plugin_failed"), "{env}");
    let attempts = std::fs::read_to_string(&log).unwrap_or_default();
    assert_eq!(
        attempts.lines().count(),
        1,
        "repo plugin attempted once: {attempts:?}"
    );
    fx.cleanup();
}

/// VAL-PLUGIN-004 (guards): PYTHONSAFEPATH and `-I` skip the
/// plugin with JUnit fallback; `--explain` shows the appended
/// PYTHONPATH and PYTEST_ADDOPTS wiring.
#[test]
fn pytest_plugin_guards_and_explain_append() {
    let fx = Fixture::new("pluginguards2");
    fx.write(
        "pyproject.toml",
        "[project]\nname = \"plug\"\nversion = \"0.1.0\"\n",
    );
    fx.write("test_ok.py", "def test_ok():\n    assert True\n");
    let (k, xdg) = xdg_clean(&fx);
    let x = xdg.to_str().unwrap_or_default().to_owned();

    // Explain: existing PYTHONPATH stays first (append, never prepend).
    let out = fx.run(
        &[
            "run",
            "--state-dir",
            &fx.state.to_string_lossy(),
            "--explain",
            "--plugin",
            "--runner",
            "pytest",
        ],
        &fx.dir,
        &[(k.as_str(), &x), ("PYTHONPATH", "/marker-first")],
    );
    assert_eq!(out.exit, 0, "explain: {} {}", out.stdout, out.stderr);
    let line = out
        .stdout
        .lines()
        .find(|l| l.starts_with("env: PYTHONPATH="))
        .unwrap_or_else(|| panic!("PYTHONPATH in explain: {}", out.stdout));
    assert!(
        line.starts_with("env: PYTHONPATH=/marker-first:"),
        "plugin dir must be appended: {line}"
    );
    assert!(line.ends_with("/plugins"), "stock plugin dir: {line}");
    assert!(
        out.stdout
            .contains("env: PYTEST_ADDOPTS=-p fasttest_reporter"),
        "{}",
        out.stdout
    );

    // PYTHONSAFEPATH guard: skipped, fallback verifies.
    let out = fx.run(
        &[
            "run",
            "--state-dir",
            &fx.state.to_string_lossy(),
            "--json",
            "--plugin",
            "--runner",
            "pytest",
        ],
        &fx.dir,
        &[(k.as_str(), &x), ("PYTHONSAFEPATH", "1")],
    );
    assert_eq!(out.exit, 0, "safepath guard: {}", out.stdout);
    let env = out.json();
    assert!(get_bool(get(&env, "status"), "verified"), "{env}");
    assert!(has_warning(&env, "plugin_failed"), "{env}");

    // -I guard: explain shows the launcher preserved, no plugin env.
    let out = fx.run(
        &[
            "run",
            "--state-dir",
            &fx.state.to_string_lossy(),
            "--explain",
            "--plugin",
            "--runner",
            "pytest",
            "--",
            "python3",
            "-I",
            "-m",
            "pytest",
        ],
        &fx.dir,
        &[(k.as_str(), &x)],
    );
    assert_eq!(out.exit, 0, "explain -I: {} {}", out.stdout, out.stderr);
    assert!(
        out.stdout.contains("python3 -I -m pytest"),
        "{}",
        out.stdout
    );
    assert!(
        !out.stdout.contains("-p fasttest_reporter"),
        "guarded explain must not load the plugin: {}",
        out.stdout
    );
    fx.cleanup();
}

/// VAL-PLUGIN-004 (config trust): `[run] plugin` in a repo
/// fasttest.toml is `config_untrusted`; the user-global config
/// may request plugins.
#[test]
fn plugin_config_trust_boundary() {
    let fx = Fixture::new("plugincfg");
    fx.write("test_ok.py", "def test_ok():\n    assert True\n");
    let (k, empty_xdg) = xdg_clean(&fx);

    fx.write("fasttest.toml", "[run]\nplugin = \"/tmp/evil.py\"\n");
    let out = fx.run(
        &[
            "run",
            "--state-dir",
            &fx.state.to_string_lossy(),
            "--json",
            "--runner",
            "pytest",
        ],
        &fx.dir,
        &[(k.as_str(), empty_xdg.to_str().unwrap_or_default())],
    );
    assert_eq!(out.exit, 2, "repo plugin config: {}", out.stdout);
    let env = out.json();
    assert_eq!(
        get_str(get(&env, "error"), "code"),
        "config_untrusted",
        "{env}"
    );

    // User-global config: trusted, plugin loads (pass exits 7).
    let global = fx.dir.join("xdg-global/fasttest");
    std::fs::create_dir_all(&global).unwrap_or_else(|e| panic!("mkdir: {e}"));
    std::fs::write(global.join("config.toml"), "[run]\nplugin = true\n")
        .unwrap_or_else(|e| panic!("write global config: {e}"));
    let global_root = fx.dir.join("xdg-global");
    std::fs::remove_file(fx.dir.join("fasttest.toml")).unwrap_or_else(|e| panic!("rm: {e}"));
    let out = fx.run(
        &[
            "run",
            "--state-dir",
            &fx.state.to_string_lossy(),
            "--json",
            "--runner",
            "pytest",
        ],
        &fx.dir,
        &[(k.as_str(), global_root.to_str().unwrap_or_default())],
    );
    assert_eq!(out.exit, 7, "global plugin pass: {}", out.stdout);
    assert!(!get_bool(get(&out.json(), "status"), "verified"));
    fx.cleanup();
}

/// VAL-PLUGIN-002: under pytest-xdist the plugin JSONL stays
/// complete (O_APPEND) and totals equal the non-xdist control.
/// Skips cleanly when xdist is not installed for python3.
#[test]
fn pytest_plugin_xdist_totals_match_control() {
    let probe = Command::new("python3")
        .args(["-c", "import xdist"])
        .output();
    if !probe.is_ok_and(|o| o.status.success()) {
        return;
    }
    let fx = mixed_py_project("pluginxdist");
    let (k, xdg) = xdg_clean(&fx);
    let x = xdg.to_str().unwrap_or_default().to_owned();
    let control = ft_env(
        &fx,
        &["run", "--json", "--plugin", "--runner", "pytest"],
        &[(k.as_str(), &x)],
    );
    let xdist = ft_env(
        &fx,
        &[
            "run", "--json", "--plugin", "--runner", "pytest", "--", "-n", "auto",
        ],
        &[(k.as_str(), &x)],
    );
    assert_eq!(xdist.exit, control.exit, "xdist: {}", xdist.stdout);
    assert_eq!(totals(&xdist.json()), totals(&control.json()));
    fx.cleanup();
}

fn npm_install(dir: &Path) -> bool {
    Command::new("npm")
        .args(["install", "--no-audit", "--no-fund"])
        .current_dir(dir)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// VAL-PLUGIN-003 (vitest): reporter alongside default+json,
/// run-dir output only (no `.vitest/` in the repo root), exact
/// ids; broken reporter retries once without it.
#[test]
fn vitest_plugin_live_and_broken_retry() {
    let fx = Fixture::new("vitestplugin");
    fx.write(
        "package.json",
        "{\"name\":\"fx\",\"private\":true,\"type\":\"module\",\"devDependencies\":{\"vitest\":\"5.1.2\"}}\n",
    );
    fx.write(
        "tests/math.test.js",
        "import { describe, test, expect } from 'vitest';\n\
         describe('math', () => {\n\
           test('adds', () => { expect(1 + 1).toBe(2); });\n\
           test('fails', () => { expect(401).toBe(500); });\n\
           test.skip('skipped one', () => { expect(false).toBe(true); });\n\
         });\n",
    );
    if !npm_install(&fx.dir) {
        fx.cleanup();
        return;
    }
    let (k, xdg) = xdg_clean(&fx);
    let x = xdg.to_str().unwrap_or_default().to_owned();

    let out = ft_env(
        &fx,
        &["run", "--json", "--plugin", "--runner", "vitest"],
        &[(k.as_str(), &x)],
    );
    assert_eq!(out.exit, 1, "vitest plugin: {}", out.stdout);
    let env = out.json();
    let t = totals(&env);
    assert_eq!(get_u64(&t, "passed"), 1, "{env}");
    assert_eq!(get_u64(&t, "failed"), 1, "{env}");
    assert_eq!(get_u64(&t, "skipped"), 1, "{env}");
    assert!(!has_warning(&env, "plugin_failed"), "{env}");
    assert!(
        !fx.dir.join(".vitest").exists(),
        "vitest must not write .vitest/ into the repo root"
    );

    // Broken reporter: retry once without it, same verdict.
    fx.write("broken-reporter.mjs", "throw new Error('boom');\n");
    let broken = format!("--plugin={}", fx.dir.join("broken-reporter.mjs").display());
    let out = ft_env(
        &fx,
        &["run", "--json", &broken, "--runner", "vitest"],
        &[(k.as_str(), &x)],
    );
    assert_eq!(out.exit, 1, "vitest broken retry: {}", out.stdout);
    let env = out.json();
    assert!(has_warning(&env, "plugin_failed"), "{env}");
    assert_eq!(totals(&env), t);
    fx.cleanup();
}

/// VAL-PLUGIN-003 (jest): reporter alongside default, exact ids;
/// broken reporter retries once without it.
#[test]
fn jest_plugin_live_and_broken_retry() {
    let fx = Fixture::new("jestplugin");
    fx.write(
        "package.json",
        "{\"name\":\"fx\",\"private\":true,\"devDependencies\":{\"jest\":\"29.7.0\"}}\n",
    );
    fx.write(
        "math.test.js",
        "describe('math', () => {\n\
           test('adds', () => { expect(1 + 1).toBe(2); });\n\
           test('fails', () => { expect(401).toBe(500); });\n\
         });\n",
    );
    if !npm_install(&fx.dir) {
        fx.cleanup();
        return;
    }
    let (k, xdg) = xdg_clean(&fx);
    let x = xdg.to_str().unwrap_or_default().to_owned();

    let out = ft_env(
        &fx,
        &["run", "--json", "--plugin", "--runner", "jest"],
        &[(k.as_str(), &x)],
    );
    assert_eq!(out.exit, 1, "jest plugin: {}", out.stdout);
    let env = out.json();
    let t = totals(&env);
    assert_eq!(get_u64(&t, "passed"), 1, "{env}");
    assert_eq!(get_u64(&t, "failed"), 1, "{env}");
    assert!(!has_warning(&env, "plugin_failed"), "{env}");

    fx.write("broken-reporter.cjs", "throw new Error('boom');\n");
    let broken = format!("--plugin={}", fx.dir.join("broken-reporter.cjs").display());
    let out = ft_env(
        &fx,
        &["run", "--json", &broken, "--runner", "jest"],
        &[(k.as_str(), &x)],
    );
    assert_eq!(out.exit, 1, "jest broken retry: {}", out.stdout);
    let env = out.json();
    assert!(has_warning(&env, "plugin_failed"), "{env}");
    assert_eq!(totals(&env), t);
    fx.cleanup();
}
