//! Reporter plugins (ADR-017, P5; VAL-PLUGIN-001..005).
//!
//! Stock plugin sources are embedded and materialized into the
//! run dir (`plugins/`) at plan/execute time, so the binary works
//! from any cwd. Loading is opt-in only (`--plugin` or the
//! user-global config key): `verify` never reaches here (the
//! service gates on `!req.verify`). When a plugin's `hello`
//! record is missing the parsers fall back to JUnit/JSON; when a
//! plugin fails to import (no hello, no outcomes, and the raw
//! streams name the plugin) the service retries exactly once
//! without it and warns `plugin_failed`.
//!
//! pytest specifics (ADR-017): the plugin dir is **appended** to
//! PYTHONPATH (never prepended) so it cannot shadow repo modules,
//! and the module is loaded via PYTEST_ADDOPTS. The plugin is
//! skipped under PYTHONSAFEPATH, `-I`, or `-E`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use fasttest_core::Framework;
use fasttest_exec::{ArtifactSpec, CommandSpec};

use crate::adapters::os;

pub const PYTEST_PLUGIN_SRC: &str = include_str!("plugins/fasttest_reporter.py");
pub const VITEST_REPORTER_SRC: &str = include_str!("plugins/fasttest-vitest-reporter.mjs");
pub const JEST_REPORTER_SRC: &str = include_str!("plugins/fasttest-jest-reporter.cjs");

pub const PYTEST_MODULE: &str = "fasttest_reporter";
pub const VITEST_REPORTER_NAME: &str = "fasttest-vitest-reporter.mjs";
pub const JEST_REPORTER_NAME: &str = "fasttest-jest-reporter.cjs";

/// Materialized plugin locations for one run.
#[derive(Debug, Clone)]
pub struct PluginFiles {
    /// Dir appended to PYTHONPATH for pytest.
    pub pytest_dir: PathBuf,
    /// Module name passed to `-p`.
    pub pytest_module: String,
    pub vitest_reporter: PathBuf,
    pub jest_reporter: PathBuf,
    /// JSONL sink path (env FASTTEST_PLUGIN_JSONL).
    pub jsonl: PathBuf,
}

/// Frameworks with a P5 reporter plugin.
pub fn supported(framework: Framework) -> bool {
    matches!(
        framework,
        Framework::Pytest | Framework::Vitest | Framework::Jest
    )
}

/// Write the stock plugin sources into `<run_dir>/plugins/` and
/// resolve custom `--plugin=<path>` overrides: a directory adds
/// its python dir (module `fasttest_reporter`, or the stem of a
/// `.py` file), a `.py` file uses its parent/stem, `.mjs`/`.js`
/// files become the vitest reporter and `.cjs` the jest reporter.
/// A nonexistent path is kept as-is: the import/load failure is
/// detected after the first attempt and retried without it.
pub fn prepare(run_dir: &Path, custom: Option<&Path>) -> Result<PluginFiles, String> {
    let stock_dir = run_dir.join("plugins");
    std::fs::create_dir_all(&stock_dir)
        .map_err(|e| format!("plugin dir {}: {e}", stock_dir.display()))?;
    for (name, src) in [
        ("fasttest_reporter.py", PYTEST_PLUGIN_SRC),
        (VITEST_REPORTER_NAME, VITEST_REPORTER_SRC),
        (JEST_REPORTER_NAME, JEST_REPORTER_SRC),
    ] {
        std::fs::write(stock_dir.join(name), src)
            .map_err(|e| format!("writing plugin {name}: {e}"))?;
    }
    let mut files = PluginFiles {
        pytest_dir: stock_dir.clone(),
        pytest_module: PYTEST_MODULE.to_owned(),
        vitest_reporter: stock_dir.join(VITEST_REPORTER_NAME),
        jest_reporter: stock_dir.join(JEST_REPORTER_NAME),
        jsonl: run_dir.join(fasttest_core::adapters::PLUGIN_JSONL_NAME),
    };
    if let Some(path) = custom {
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().into_owned())
            .unwrap_or_default();
        if path.is_dir() {
            files.pytest_dir = path.to_path_buf();
            let vitest = path.join(VITEST_REPORTER_NAME);
            if vitest.is_file() {
                files.vitest_reporter = vitest;
            }
            let jest = path.join(JEST_REPORTER_NAME);
            if jest.is_file() {
                files.jest_reporter = jest;
            }
        } else if ext == "py" {
            if let Some(parent) = path.parent() {
                files.pytest_dir = parent.to_path_buf();
            }
            if let Some(stem) = path.file_stem() {
                files.pytest_module = stem.to_string_lossy().into_owned();
            }
        } else if ext == "mjs" || ext == "js" {
            files.vitest_reporter = path.to_path_buf();
        } else if ext == "cjs" {
            files.jest_reporter = path.to_path_buf();
        } else if !path.is_file() {
            // Nonexistent custom path: point pytest at its parent
            // (or the path itself as a dir) so the import fails
            // cleanly and the retry-without-plugin path fires.
            files.pytest_dir = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map_or_else(|| path.to_path_buf(), Path::to_path_buf);
            if let Some(stem) = path.file_stem()
                && ext == "py"
            {
                files.pytest_module = stem.to_string_lossy().into_owned();
            }
            files.vitest_reporter = path.to_path_buf();
            files.jest_reporter = path.to_path_buf();
        }
    }
    Ok(files)
}

/// Effective env value for `key`: the spec's own set wins, else
/// the process environment (the child inherits it).
fn effective_env<'a>(spec: &'a CommandSpec, key: &str) -> Option<&'a OsString> {
    spec.env.set.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn env_set(spec: &mut CommandSpec, key: &str, value: &OsString) {
    if let Some(slot) = spec.env.set.iter_mut().find(|(k, _)| k == key) {
        slot.1 = value.clone();
    } else {
        spec.env.set.push((os(key), value.clone()));
    }
}

/// Append `dir` to PYTHONPATH (never prepend: repo modules must
/// win over the plugin dir, VAL-PLUGIN-004).
fn append_pythonpath(spec: &mut CommandSpec, dir: &Path) {
    let existing = effective_env(spec, "PYTHONPATH")
        .map(|v| v.to_string_lossy().into_owned())
        .or_else(|| std::env::var("PYTHONPATH").ok())
        .unwrap_or_default();
    let dir_s = dir.to_string_lossy();
    let joined = if existing.is_empty() {
        dir_s.into_owned()
    } else if existing.split(':').any(|p| p == dir_s) {
        existing
    } else {
        format!("{existing}:{dir_s}")
    };
    env_set(spec, "PYTHONPATH", &os(&joined));
}

/// Append `-p <module>` to PYTEST_ADDOPTS unless already present.
fn append_pytest_addopts(spec: &mut CommandSpec, module: &str) {
    let existing = effective_env(spec, "PYTEST_ADDOPTS")
        .map(|v| v.to_string_lossy().into_owned())
        .or_else(|| std::env::var("PYTEST_ADDOPTS").ok())
        .unwrap_or_default();
    let needle = format!("-p {module}");
    let needle_eq = format!("-p{module}");
    if existing.split_whitespace().any(|t| t == module)
        || existing.contains(&needle)
        || existing.contains(&needle_eq)
    {
        env_set(spec, "PYTEST_ADDOPTS", &os(&existing));
        return;
    }
    let joined = if existing.trim().is_empty() {
        needle
    } else {
        format!("{} {needle}", existing.trim())
    };
    env_set(spec, "PYTEST_ADDOPTS", &os(&joined));
}

/// Whether a short-flag bundle token (`-I`, `-E`, `-IE`, `-sI`…)
/// carries I or E. Only applied to python-prefix tokens, never to
/// pytest's own bundled flags like `-rfE`.
fn python_flag_bundle_has_ie(token: &str) -> bool {
    let Some(rest) = token.strip_prefix('-') else {
        return false;
    };
    if rest.is_empty() || rest.starts_with('-') {
        return false;
    }
    rest.chars().all(|c| "IEsSBu".contains(c)) && rest.chars().any(|c| c == 'I' || c == 'E')
}

/// Env/argv guards (ADR-017): the pytest plugin is skipped under
/// PYTHONSAFEPATH, `-I`, or `-E`. `prefix` is the launcher prefix
/// (`python -I -m pytest`); `-I`/`-E` as exact user tokens also
/// guard (pytest itself has no such flags).
pub fn pytest_guards_block(prefix: &[OsString], user_args: &[OsString]) -> bool {
    if std::env::var_os("PYTHONSAFEPATH").is_some_and(|v| !v.is_empty()) {
        return true;
    }
    for tok in prefix {
        let s = tok.to_string_lossy();
        if s == "--isolated" || python_flag_bundle_has_ie(&s) {
            return true;
        }
    }
    user_args.iter().any(|a| {
        let s = a.to_string_lossy();
        s == "-I" || s == "-E" || s == "--isolated"
    })
}

/// Apply plugin wiring to a planned spec: env for pytest,
/// reporter argv for vitest/jest (alongside the default
/// reporter), the JSONL artifact, and FASTTEST_PLUGIN_JSONL.
pub fn apply(spec: &mut CommandSpec, framework: Framework, files: &PluginFiles) {
    env_set(
        spec,
        "FASTTEST_PLUGIN_JSONL",
        &os(&files.jsonl.to_string_lossy()),
    );
    match framework {
        Framework::Pytest => {
            append_pythonpath(spec, &files.pytest_dir);
            append_pytest_addopts(spec, &files.pytest_module);
        }
        Framework::Vitest => {
            let arg = format!("--reporter={}", files.vitest_reporter.display());
            if !spec.argv.iter().any(|a| a.to_string_lossy() == arg) {
                spec.argv.push(os(&arg));
            }
        }
        Framework::Jest => {
            let arg = format!("--reporters={}", files.jest_reporter.display());
            if !spec.argv.iter().any(|a| a.to_string_lossy() == arg) {
                spec.argv.push(os(&arg));
            }
        }
        _ => {}
    }
    spec.artifacts.push(ArtifactSpec {
        source: files.jsonl.clone(),
        name: fasttest_core::adapters::PLUGIN_JSONL_NAME.to_owned(),
    });
}

/// Import/load-failure signature in the raw streams: the text
/// names the plugin module/reporter file. The caller also
/// requires no `hello` record and zero parsed outcomes, so a
/// genuine test failure that merely mentions the name (plugin
/// loaded fine) never triggers the retry.
pub fn failure_signature(framework: Framework, files: &PluginFiles, raw_text: &str) -> bool {
    match framework {
        Framework::Pytest => raw_text.contains(&files.pytest_module),
        Framework::Vitest => {
            raw_text.contains(&files.vitest_reporter.display().to_string())
                || raw_text.contains(VITEST_REPORTER_NAME)
                || files
                    .vitest_reporter
                    .file_name()
                    .is_some_and(|n| raw_text.contains(&*n.to_string_lossy()))
        }
        Framework::Jest => {
            raw_text.contains("adding the reporter")
                || raw_text.contains(&files.jest_reporter.display().to_string())
                || files
                    .jest_reporter
                    .file_name()
                    .is_some_and(|n| raw_text.contains(&*n.to_string_lossy()))
        }
        _ => false,
    }
}

/// Remove first-attempt outputs before the retry-without-plugin
/// executes into the same run dir (the supervisor opens the raw
/// stream files O_APPEND, so leftovers must not survive).
pub fn clean_run_outputs(run_dir: &Path) {
    for name in [
        "stdout",
        "stderr",
        "junit.xml",
        "vitest.json",
        "jest.json",
        fasttest_core::adapters::PLUGIN_JSONL_NAME,
    ] {
        let _ = std::fs::remove_file(run_dir.join(name));
    }
    let artifacts = run_dir.join("artifacts");
    let _ = std::fs::remove_dir_all(&artifacts);
    let _ = std::fs::create_dir_all(&artifacts);
}

/// Read up to `limit` bytes from the head+tail of a raw stream
/// file (lossy) for failure-signature scans.
pub fn raw_head_tail(path: &Path, limit: usize) -> String {
    let Ok(bytes) = std::fs::read(path) else {
        return String::new();
    };
    if bytes.len() <= limit {
        return String::from_utf8_lossy(&bytes).into_owned();
    }
    let half = limit / 2;
    let mut out = String::from_utf8_lossy(&bytes[..half]).into_owned();
    out.push_str(&String::from_utf8_lossy(&bytes[bytes.len() - half..]));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use fasttest_exec::EnvDelta;

    fn spec_with(argv: &[&str], env: &[(&str, &str)]) -> CommandSpec {
        let mut s = CommandSpec::new(
            argv.iter().map(OsString::from).collect(),
            PathBuf::from("/tmp"),
        );
        for (k, v) in env {
            s.env.set.push((os(k), os(v)));
        }
        let _ = EnvDelta::default();
        s
    }

    fn env_of<'a>(s: &'a CommandSpec, key: &str) -> Option<String> {
        s.env
            .set
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.to_string_lossy().into_owned())
    }

    #[test]
    fn pythonpath_appended_never_prepended() {
        let dir = std::env::temp_dir().join("fasttest-plugin-test");
        let files = PluginFiles {
            pytest_dir: dir.clone(),
            pytest_module: PYTEST_MODULE.to_owned(),
            vitest_reporter: dir.join(VITEST_REPORTER_NAME),
            jest_reporter: dir.join(JEST_REPORTER_NAME),
            jsonl: dir.join("fasttest-plugin.jsonl"),
        };
        let mut s = spec_with(&["pytest"], &[("PYTHONPATH", "/repo")]);
        apply(&mut s, Framework::Pytest, &files);
        assert_eq!(
            env_of(&s, "PYTHONPATH").as_deref(),
            Some(format!("/repo:{}", dir.display()).as_str())
        );
        assert_eq!(
            env_of(&s, "PYTEST_ADDOPTS").as_deref(),
            Some("-p fasttest_reporter")
        );
        // Idempotent: a second apply does not duplicate.
        apply(&mut s, Framework::Pytest, &files);
        assert_eq!(
            env_of(&s, "PYTHONPATH").as_deref(),
            Some(format!("/repo:{}", dir.display()).as_str())
        );
    }

    #[test]
    fn guards_detect_python_isolation_flags() {
        let argv = |p: &[&str]| p.iter().map(OsString::from).collect::<Vec<_>>();
        assert!(pytest_guards_block(
            &argv(&["python", "-I", "-m", "pytest"]),
            &[]
        ));
        assert!(pytest_guards_block(
            &argv(&["python", "-IE", "-m", "pytest"]),
            &[]
        ));
        assert!(!pytest_guards_block(
            &argv(&["python", "-m", "pytest"]),
            &argv(&["-rfE"])
        ));
        assert!(pytest_guards_block(&argv(&["pytest"]), &argv(&["-I"])));
    }
}
