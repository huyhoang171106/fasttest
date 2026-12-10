//! Shared helpers for the CLI contract tests: temp fixtures driven
//! through the real binary (`CARGO_BIN_EXE_fasttest`).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

pub fn bin_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fasttest"))
}

static COUNTER: AtomicUsize = AtomicUsize::new(0);

/// A temp directory fixture with its own fasttest state dir.
pub struct Fixture {
    pub dir: PathBuf,
    pub state: PathBuf,
}

impl Fixture {
    /// Create `<tmp>/fasttest-contract-<pid>-<n>-<tag>/proj` with a
    /// git repo (root discovery + tree hash) and an isolated state dir.
    pub fn new(tag: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let base = std::env::temp_dir().join(format!(
            "fasttest-contract-{}-{n}-{tag}",
            std::process::id()
        ));
        let proj = base.join("proj");
        let state = base.join("state");
        std::fs::create_dir_all(&proj).unwrap_or_else(|e| panic!("mkdir {}: {e}", proj.display()));
        let git_ok = Command::new("git")
            .args(["init", "-q"])
            .current_dir(&proj)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        assert!(git_ok, "git init must succeed for fixtures");
        Self { dir: proj, state }
    }

    pub fn write(&self, rel: &str, body: &str) {
        let path = self.dir.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .unwrap_or_else(|e| panic!("mkdir {}: {e}", parent.display()));
        }
        std::fs::write(&path, body).unwrap_or_else(|e| panic!("write {rel}: {e}"));
    }

    pub fn append(&self, rel: &str, body: &str) {
        use std::io::Write as _;
        let path = self.dir.join(rel);
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap_or_else(|e| panic!("open {rel}: {e}"));
        f.write_all(body.as_bytes())
            .unwrap_or_else(|e| panic!("append {rel}: {e}"));
    }

    /// Run the binary with `--state-dir <state>` injected after the
    /// subcommand. `args[0]` is the subcommand.
    pub fn ft(&self, args: &[&str]) -> Out {
        let mut full: Vec<String> = Vec::new();
        if let Some((first, rest)) = args.split_first() {
            full.push((*first).to_owned());
            full.push("--state-dir".to_owned());
            full.push(self.state.to_string_lossy().into_owned());
            full.extend(rest.iter().map(|s| (*s).to_owned()));
        }
        let refs: Vec<&str> = full.iter().map(String::as_str).collect();
        self.run(&refs, &self.dir, &[])
    }

    /// Run the binary with explicit argv (no state injection), cwd,
    /// and extra env vars.
    pub fn run(&self, args: &[&str], cwd: &Path, envs: &[(&str, &str)]) -> Out {
        self.run_env(args, cwd, envs, &[])
    }

    /// Like [`Fixture::run`], additionally removing `removed` names
    /// from the child environment (cross-session redaction probes
    /// read back from a process that never had the producing run's
    /// secret).
    pub fn run_env(
        &self,
        args: &[&str],
        cwd: &Path,
        envs: &[(&str, &str)],
        removed: &[&str],
    ) -> Out {
        let mut cmd = Command::new(bin_path());
        cmd.args(args).current_dir(cwd);
        for name in [
            "FASTTEST_STATE_DIR",
            "FASTTEST_RUN_TIMEOUT",
            "FASTTEST_RUN_SUMMARY_MAX_BYTES",
            "FASTTEST_RUN_MAX_RAW_BYTES",
            "FASTTEST_RUN_FLAKY",
        ] {
            cmd.env_remove(name);
        }
        for name in removed {
            cmd.env_remove(name);
        }
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let out = cmd
            .output()
            .unwrap_or_else(|e| panic!("spawn fasttest: {e}"));
        Out {
            exit: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    pub fn cleanup(&self) {
        if let Some(base) = self.dir.parent() {
            let _ = std::fs::remove_dir_all(base);
        }
    }
}

pub struct Out {
    pub exit: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Out {
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("stdout is not JSON: {e}\n{}", self.stdout))
    }
}

/// Value-or-panic index helpers (avoid `unwrap` under workspace lints).
pub fn get<'a>(v: &'a serde_json::Value, key: &str) -> &'a serde_json::Value {
    v.get(key)
        .unwrap_or_else(|| panic!("missing key {key} in {v}"))
}

pub fn get_str<'a>(v: &'a serde_json::Value, key: &str) -> &'a str {
    get(v, key)
        .as_str()
        .unwrap_or_else(|| panic!("key {key} is not a string in {v}"))
}

pub fn get_u64(v: &serde_json::Value, key: &str) -> u64 {
    get(v, key)
        .as_u64()
        .unwrap_or_else(|| panic!("key {key} is not a number in {v}"))
}

pub fn get_bool(v: &serde_json::Value, key: &str) -> bool {
    get(v, key)
        .as_bool()
        .unwrap_or_else(|| panic!("key {key} is not a bool in {v}"))
}

/// Standard 1-pass/1-fail pytest fixture content (golden-matched).
pub const PYTEST_MIXED: &str = "\
def test_add():
    assert 1 + 1 == 2

def test_fail():
    assert 1 + 1 == 3, \"math broke\"
";

pub fn golden_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/contract")
        .join(name)
}

pub fn run_pytest_fixture(tag: &str) -> Fixture {
    let fx = Fixture::new(tag);
    fx.write(
        "pyproject.toml",
        "[project]\nname = \"contract\"\nversion = \"0.1.0\"\n",
    );
    fx.write("test_math.py", PYTEST_MIXED);
    fx
}
