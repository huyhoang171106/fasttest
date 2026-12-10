//! P3 selection contract tests (ADR-009; VAL-SELECT-001..016,
//! VAL-CLI-008): classifier triggers with reasons, graph/native
//! tiers, baseline + scope_key semantics, git gc survival,
//! worktrees, T1c no-.git-writes, S1/S2 invariants, mutation
//! recall. Driven through the real binary on real-runner
//! fixtures in isolated state dirs.

use super::common::{Fixture, bin_path};
use serde_json::Value;
use std::fmt::Debug;
use std::path::{Path, PathBuf};
use std::process::Command;

/// `expect` replacement (workspace clippy denies `expect_used`).
trait Ex<T> {
    fn ex(self, ctx: &str) -> T;
}

impl<T, E: Debug> Ex<T> for Result<T, E> {
    fn ex(self, ctx: &str) -> T {
        self.unwrap_or_else(|e| panic!("{ctx}: {e:?}"))
    }
}

impl<T> Ex<T> for Option<T> {
    fn ex(self, ctx: &str) -> T {
        self.unwrap_or_else(|| panic!("{ctx}"))
    }
}

fn git(cwd: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .ex("git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn tool_ok(name: &str) -> bool {
    Command::new(name)
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn ptr<'a>(v: &'a Value, path: &str) -> Option<&'a Value> {
    v.pointer(path)
}

fn s(v: &str) -> Value {
    Value::String(v.to_owned())
}

fn plan_data(fx: &Fixture, runner: &str) -> Value {
    let out = fx.ft(&["plan", "--runner", runner, "--json"]);
    assert_eq!(out.exit, 0, "plan stderr: {}", out.stderr);
    out.json()["data"].clone()
}

fn baseline(fx: &Fixture, runner: &str) -> Value {
    let out = fx.ft(&["run", "--runner", runner, "--json"]);
    assert_eq!(
        out.exit, 0,
        "baseline stdout: {} stderr: {}",
        out.stdout, out.stderr
    );
    let value = out.json();
    assert_eq!(
        ptr(&value, "/status/verified"),
        Some(&Value::Bool(true)),
        "baseline must be verified: {value}"
    );
    value
}

fn reasons(data: &Value) -> Vec<String> {
    ptr(data, "/scope/reasons")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

const CORE_OK: &str = "pub fn value() -> i32 { 41 }\npub fn add_one(v: i32) -> i32 { v + 1 }\n#[cfg(test)]\nmod t { use super::*; #[test] fn core_ok() { assert_eq!(add_one(value()), 42) } }\n// filler a\n// filler b\n";
const CORE_BROKEN: &str = "pub fn value() -> i32 { 41 }\npub fn add_one(v: i32) -> i32 { v + 99 }\n#[cfg(test)]\nmod t { use super::*; #[test] fn core_ok() { assert_eq!(add_one(value()), 42) } }\n// filler a\n// filler b\n";
const CORE_COMMENT: &str = "pub fn value() -> i32 { 41 }\npub fn add_one(v: i32) -> i32 { v + 1 } // harmless\n#[cfg(test)]\nmod t { use super::*; #[test] fn core_ok() { assert_eq!(add_one(value()), 42) } }\n// filler a\n// filler b\n";

/// Workspace core <- mid <- app, plus unrelated `other` and a
/// proc-macro crate `pm`. Cargo.lock is pre-generated so the
/// baseline manifest contains it (a lockfile appearing during
/// the baseline run would itself be a lockfile change).
fn cargo_ws(tag: &str) -> Fixture {
    let fx = Fixture::new(tag);
    fx.write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"core\", \"mid\", \"app\", \"other\", \"pm\"]\nresolver = \"2\"\n",
    );
    fx.write(
        "core/Cargo.toml",
        "[package]\nname = \"core\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    fx.write(
        "mid/Cargo.toml",
        "[package]\nname = \"mid\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\ncore = { path = \"../core\" }\n",
    );
    fx.write(
        "app/Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\nmid = { path = \"../mid\" }\n",
    );
    fx.write(
        "other/Cargo.toml",
        "[package]\nname = \"other\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    fx.write(
        "pm/Cargo.toml",
        "[package]\nname = \"pm\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[lib]\nproc-macro = true\n",
    );
    fx.write("core/src/lib.rs", CORE_OK);
    fx.write(
        "mid/src/lib.rs",
        "pub fn mid() -> i32 { core::add_one(core::value()) }\n#[cfg(test)]\nmod t { use super::*; #[test] fn mid_ok() { assert_eq!(mid(), 42) } }\n",
    );
    fx.write(
        "app/src/main.rs",
        "fn main() { assert_eq!(mid::mid(), 42); println!(\"ok\"); }\n#[cfg(test)]\nmod t { #[test] fn app_ok() { assert_eq!(mid::mid(), 42) } }\n",
    );
    fx.write(
        "other/src/lib.rs",
        "pub fn zed() -> i32 { 7 }\n#[cfg(test)]\nmod t { use super::*; #[test] fn other_ok() { assert_eq!(zed(), 7) } }\n",
    );
    fx.write(
        "pm/src/lib.rs",
        "extern crate proc_macro;\n// filler a\n// filler b\n#[proc_macro]\npub fn m(_i: proc_macro::TokenStream) -> proc_macro::TokenStream { proc_macro::TokenStream::new() }\n",
    );
    let lock = Command::new("cargo")
        .args(["generate-lockfile"])
        .current_dir(&fx.dir)
        .output()
        .ex("cargo generate-lockfile");
    assert!(lock.status.success(), "generate-lockfile failed");
    git(&fx.dir, &["add", "-A"]);
    git(
        &fx.dir,
        &[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-qm",
            "fixture",
        ],
    );
    fx
}

#[test]
fn cargo_graph_closure_subset_and_exit7() {
    if !tool_ok("cargo") {
        eprintln!("skip: cargo unavailable");
        return;
    }
    let fx = cargo_ws("sel-cargo-closure");
    baseline(&fx, "cargo");

    // Mutation in the base crate: closure core+mid+app, not other.
    fx.write("core/src/lib.rs", CORE_BROKEN);
    let data = plan_data(&fx, "cargo");
    assert_eq!(ptr(&data, "/scope/kind"), Some(&s("affected")), "{data}");
    assert_eq!(ptr(&data, "/scope/tier"), Some(&s("graph")), "{data}");
    let selected: Vec<&str> = data["selected"]
        .as_array()
        .ex("selected")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert_eq!(selected, vec!["app", "core", "mid"], "closure: {data}");

    // Affected run catches the mutation (VAL-SELECT-013).
    let out = fx.ft(&["run", "--runner", "cargo", "--affected", "--json"]);
    assert_eq!(out.exit, 1, "mutation must fail: {}", out.stderr);
    let value = out.json();
    assert_eq!(ptr(&value, "/status/verified"), Some(&Value::Bool(false)));
    assert_eq!(
        ptr(&value, "/data/totals/passed"),
        Some(&Value::Number(0.into()))
    );

    // Passing change: subset pass is exit 7, never verified (S1).
    fx.write("core/src/lib.rs", CORE_COMMENT);
    let out = fx.ft(&["run", "--runner", "cargo", "--affected", "--json"]);
    assert_eq!(out.exit, 7, "subset pass must exit 7: {}", out.stdout);
    let value = out.json();
    assert_eq!(ptr(&value, "/status/verified"), Some(&Value::Bool(false)));
    assert_eq!(
        ptr(&value, "/data/totals/passed"),
        Some(&Value::Number(3.into())),
        "only closure packages run: {value}"
    );
    fx.cleanup();
}

#[test]
fn plan_spawns_nothing_and_matches_run_selection() {
    if !tool_ok("cargo") {
        eprintln!("skip: cargo unavailable");
        return;
    }
    let fx = cargo_ws("sel-plan-eq");
    baseline(&fx, "cargo");
    fx.write("core/src/lib.rs", CORE_COMMENT);

    let runs_before = run_dir_count(&fx.state);
    let data = plan_data(&fx, "cargo");
    assert_eq!(ptr(&data, "/spawns"), Some(&Value::Bool(false)));
    assert_eq!(run_dir_count(&fx.state), runs_before, "plan created a run");

    // --explain agrees with plan (VAL-CLI-008) and spawns nothing.
    let out = fx.ft(&[
        "run",
        "--runner",
        "cargo",
        "--affected",
        "--explain",
        "--json",
    ]);
    assert_eq!(out.exit, 0, "explain stderr: {}", out.stderr);
    let explained = out.json();
    assert_eq!(
        explained["data"]["selection_scope"], data["scope"],
        "explain scope != plan scope"
    );
    assert_eq!(
        explained["data"]["selector_args"], data["selector_args"],
        "explain selector_args != plan selector_args"
    );
    assert_eq!(run_dir_count(&fx.state), runs_before);

    // The real affected run selects identically (S2), and the
    // explained argv carries the plan's selector args.
    let out = fx.ft(&["run", "--runner", "cargo", "--affected", "--json"]);
    let value = out.json();
    assert_eq!(value["status"]["scope"], data["scope"]);
    let argv: Vec<&str> = explained["data"]["argv"]
        .as_array()
        .ex("explain argv")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    for arg in data["selector_args"].as_array().ex("selector_args") {
        let arg = arg.as_str().ex("arg");
        assert!(argv.contains(&arg), "explain argv {argv:?} missing {arg}");
    }
    fx.cleanup();
}

fn run_dir_count(state: &Path) -> usize {
    std::fs::read_dir(state.join("runs"))
        .map(|d| d.count())
        .unwrap_or(0)
}

#[test]
fn classifier_triggers_full_with_reasons() {
    if !tool_ok("cargo") {
        eprintln!("skip: cargo unavailable");
        return;
    }
    let fx = cargo_ws("sel-classifier");
    baseline(&fx, "cargo");
    let lock_orig = std::fs::read_to_string(fx.dir.join("Cargo.lock")).ex("lock");

    let check = |label: &str, prefix: &str, setup: &dyn Fn(), teardown: &dyn Fn()| {
        setup();
        let data = plan_data(&fx, "cargo");
        assert_eq!(
            ptr(&data, "/scope/kind"),
            Some(&s("full")),
            "{label}: expected full, got {data}"
        );
        let rs = reasons(&data);
        assert!(
            rs.iter().any(|r| r.starts_with(prefix)),
            "{label}: reasons {rs:?} missing prefix {prefix}"
        );
        teardown();
    };

    check(
        "lockfile",
        "lockfile_changed:",
        &|| fx.write("Cargo.lock", &format!("{lock_orig}# tamper\n")),
        &|| fx.write("Cargo.lock", &lock_orig),
    );
    check(
        "toolchain",
        "toolchain_changed:",
        &|| fx.write("rust-toolchain.toml", "[toolchain]\nchannel=\"stable\"\n"),
        &|| remove(&fx.dir.join("rust-toolchain.toml")),
    );
    check(
        "ci",
        "ci_config_changed:",
        &|| fx.write(".github/workflows/ci.yml", "name: ci\n"),
        &|| remove(&fx.dir.join(".github")),
    );
    check(
        "env file",
        "env_file_changed:",
        &|| fx.write(".env", "X=1\n"),
        &|| remove(&fx.dir.join(".env")),
    );
    check(
        "build.rs",
        "build_script_changed:",
        &|| fx.write("core/build.rs", "fn main() {}\n"),
        &|| remove(&fx.dir.join("core/build.rs")),
    );
    check(
        "config",
        "config_changed:",
        &|| fx.write("vitest.config.ts", "export default {};\n"),
        &|| remove(&fx.dir.join("vitest.config.ts")),
    );
    check(
        "cargo config",
        "config_changed:",
        &|| {
            let p = fx.dir.join("core/Cargo.toml");
            let orig = std::fs::read_to_string(&p).ex("toml");
            fx.write("core/Cargo.toml", &format!("{orig}# change\n"));
        },
        &|| git(&fx.dir, &["checkout", "--", "core/Cargo.toml"]),
    );
    check(
        "always_full_glob",
        "always_full_glob:",
        &|| fx.write("fixtures/data.txt", "x\n"),
        &|| remove(&fx.dir.join("fixtures")),
    );
    check(
        "include",
        "include_target_changed:",
        &|| {
            fx.write(
                "core/src/lib.rs",
                &format!("{CORE_OK}include!(\"helper.rs\");\n"),
            )
        },
        &|| fx.write("core/src/lib.rs", CORE_OK),
    );
    check(
        "deletion",
        "file_deleted:",
        &|| remove(&fx.dir.join("core/src/lib.rs")),
        &|| fx.write("core/src/lib.rs", CORE_OK),
    );
    check(
        "rename",
        "file_renamed:",
        &|| {
            std::fs::rename(
                fx.dir.join("core/src/lib.rs"),
                fx.dir.join("core/src/moved.rs"),
            )
            .ex("rename");
        },
        &|| {
            remove(&fx.dir.join("core/src/moved.rs"));
            fx.write("core/src/lib.rs", CORE_OK);
        },
    );
    check(
        "proc-macro crate",
        "proc_macro_crate_changed:",
        &|| {
            let p = fx.dir.join("pm/src/lib.rs");
            let orig = std::fs::read_to_string(&p).ex("pm");
            fx.write("pm/src/lib.rs", &format!("{orig}// change\n"));
        },
        &|| git(&fx.dir, &["checkout", "--", "pm/src/lib.rs"]),
    );
    check(
        "ratio",
        "changed_ratio_exceeded:",
        &|| {
            fx.write("core/src/lib.rs", CORE_COMMENT);
            fx.write(
                "mid/src/lib.rs",
                "pub fn mid() -> i32 { core::add_one(core::value()) } // change\n#[cfg(test)]\nmod t { use super::*; #[test] fn mid_ok() { assert_eq!(mid(), 42) } }\n",
            );
        },
        &|| {
            fx.write("core/src/lib.rs", CORE_OK);
            git(&fx.dir, &["checkout", "--", "mid/src/lib.rs"]);
        },
    );
    check(
        "unmapped",
        "unmapped_file:",
        &|| fx.write("docs/notes.md", "hi\n"),
        &|| remove(&fx.dir.join("docs")),
    );
    fx.cleanup();
}

fn remove(path: &Path) {
    if path.is_dir() {
        let _ = std::fs::remove_dir_all(path);
    } else {
        let _ = std::fs::remove_file(path);
    }
}

/// VAL-SELECT-001 regression: a change to ONLY an `include!` /
/// `include_str!` target must force Full, even though the
/// including file (`core/src/lib.rs`) is unchanged. Before the
/// fix, `content_flags` only scanned changed `.rs` files, so the
/// target-only change slipped through as a cargo-graph subset and
/// a broken helper could be missed by packages outside the closure
/// (and the run reported the wrong scope).
#[test]
fn include_target_only_change_forces_full() {
    if !tool_ok("cargo") {
        eprintln!("skip: cargo unavailable");
        return;
    }
    let fx = cargo_ws("sel-include-target");
    // Baseline tree: lib.rs includes helper.rs and embeds data.txt.
    fx.write("core/src/helper.rs", "pub fn helper() -> i32 { 42 }\n");
    fx.write("core/src/data.txt", "hello\n");
    fx.write(
        "core/src/lib.rs",
        &format!(
            "{CORE_OK}pub const DATA: &str = include_str!(\"data.txt\");\n\
             include!(\"helper.rs\");\n\
             #[cfg(test)]\nmod t2 {{ use super::*; \
             #[test] fn helper_and_data_ok() {{ assert_eq!(helper(), 42); assert_eq!(DATA, \"hello\\n\"); }} }}\n"
        ),
    );
    git(&fx.dir, &["add", "-A"]);
    git(
        &fx.dir,
        &[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-qm",
            "include-targets",
        ],
    );
    baseline(&fx, "cargo");

    // (a) Break ONLY helper.rs (the include! target). The
    // affected run must go Full (not the core/mid/app subset) and
    // must catch the break.
    fx.write("core/src/helper.rs", "pub fn helper() -> i32 { 0 }\n");
    let data = plan_data(&fx, "cargo");
    assert_eq!(ptr(&data, "/scope/kind"), Some(&s("full")), "{data}");
    let rs = reasons(&data);
    assert!(
        rs.iter()
            .any(|r| r == "include_target_changed:core/src/helper.rs"),
        "helper.rs target change: reasons {rs:?}"
    );
    let out = fx.ft(&["run", "--runner", "cargo", "--affected", "--json"]);
    assert_eq!(
        out.exit, 1,
        "include-target break must fail: {}",
        out.stderr
    );
    let value = out.json();
    assert_eq!(ptr(&value, "/status/verified"), Some(&Value::Bool(false)));
    assert_eq!(
        ptr(&value, "/status/scope/kind"),
        Some(&s("full")),
        "{value}"
    );

    // (b) Target-only include_str! change: content change in
    // data.txt alone must also force Full.
    fx.write("core/src/helper.rs", "pub fn helper() -> i32 { 42 }\n");
    fx.write("core/src/data.txt", "changed\n");
    let data = plan_data(&fx, "cargo");
    assert_eq!(ptr(&data, "/scope/kind"), Some(&s("full")), "{data}");
    let rs = reasons(&data);
    assert!(
        rs.iter()
            .any(|r| r == "include_target_changed:core/src/data.txt"),
        "data.txt target change: reasons {rs:?}"
    );
    fx.cleanup();
}

#[test]
fn no_baseline_and_not_git_are_full_with_reasons() {
    if !tool_ok("cargo") {
        eprintln!("skip: cargo unavailable");
        return;
    }
    // No verified run yet.
    let fx = cargo_ws("sel-no-baseline");
    let data = plan_data(&fx, "cargo");
    assert_eq!(ptr(&data, "/scope/kind"), Some(&s("full")), "{data}");
    assert!(
        reasons(&data).iter().any(|r| r == "no_baseline"),
        "reasons: {:?}",
        reasons(&data)
    );
    fx.cleanup();

    // Not a git repo.
    let dir: PathBuf = std::env::temp_dir().join(format!("ft-sel-nogit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).ex("mkdir");
    std::fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname=\"x\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
    )
    .ex("toml");
    std::fs::write(dir.join("src/lib.rs"), "pub fn f() {}\n").ex("lib");
    let state = dir.parent().ex("parent").join("ft-sel-nogit-state");
    let _ = std::fs::remove_dir_all(&state);
    let out = Command::new(bin_path())
        .args([
            "plan",
            "--state-dir",
            state.to_str().ex("state"),
            "--runner",
            "cargo",
            "--json",
        ])
        .current_dir(&dir)
        .output()
        .ex("plan");
    assert!(out.status.success(), "plan failed");
    let value: Value = serde_json::from_slice(&out.stdout).ex("json");
    let rs = reasons(&value["data"]);
    assert!(rs.iter().any(|r| r == "not_git_repo"), "reasons: {rs:?}");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&state);
}

#[test]
fn baseline_evidence_below_parsed_forces_full() {
    if !tool_ok("cargo") {
        eprintln!("skip: cargo unavailable");
        return;
    }
    let fx = cargo_ws("sel-evidence");
    // Explicit base: a heuristic wrap run's manifest is not
    // parsed-evidence proof of a green tree.
    let out = fx.ft(&["wrap", "--json", "--", "sh", "-c", "true"]);
    // Wrap scope is never verified, so exit 7 is expected.
    assert!(
        matches!(out.exit, 0 | 7),
        "wrap exit {} stderr: {}",
        out.exit,
        out.stderr
    );
    let wrap_value = out.json();
    let run_id = wrap_value["run_id"].as_str().ex("run_id").to_owned();
    let prefix = &run_id[..12];
    fx.write("core/src/lib.rs", CORE_COMMENT);
    let out = fx.ft(&["plan", "--runner", "cargo", "--base", prefix, "--json"]);
    assert_eq!(out.exit, 0, "plan stderr: {}", out.stderr);
    let data = out.json()["data"].clone();
    assert_eq!(ptr(&data, "/scope/kind"), Some(&s("full")), "{data}");
    assert!(
        reasons(&data)
            .iter()
            .any(|r| r == "previous_evidence_below_parsed"),
        "reasons: {:?}",
        reasons(&data)
    );
    fx.cleanup();
}

#[test]
fn baseline_survives_git_gc_and_failed_run_does_not_rebaseline() {
    if !tool_ok("cargo") {
        eprintln!("skip: cargo unavailable");
        return;
    }
    let fx = cargo_ws("sel-gc");
    baseline(&fx, "cargo");
    fx.write("core/src/lib.rs", CORE_BROKEN);

    // Failed affected run must not become the baseline.
    let out = fx.ft(&["run", "--runner", "cargo", "--affected", "--json"]);
    assert_eq!(out.exit, 1);
    let before = plan_data(&fx, "cargo");
    git(&fx.dir, &["gc", "--prune=now", "-q"]);
    let after = plan_data(&fx, "cargo");
    assert_eq!(before["scope"], after["scope"], "gc changed the plan");
    assert_eq!(ptr(&after, "/scope/kind"), Some(&s("affected")), "{after}");
    fx.cleanup();
}

#[test]
fn worktrees_have_independent_workspaces() {
    if !tool_ok("cargo") {
        eprintln!("skip: cargo unavailable");
        return;
    }
    let fx = cargo_ws("sel-worktree");
    let base = fx.dir.parent().ex("base").to_owned();
    let wt2: PathBuf = base.join("wt2");
    let _ = std::fs::remove_dir_all(&wt2);
    git(
        &fx.dir,
        &["worktree", "add", "-q", wt2.to_str().ex("wt2"), "HEAD"],
    );
    let xdg: PathBuf = base.join("xdg");
    let _ = std::fs::remove_dir_all(&xdg);
    let run_default = |cwd: &Path, args: &[&str]| -> Value {
        let out = Command::new(bin_path())
            .args(args)
            .current_dir(cwd)
            .env("XDG_STATE_HOME", &xdg)
            .env_remove("FASTTEST_STATE_DIR")
            .output()
            .ex("binary");
        assert!(
            out.status.success(),
            "{args:?} in {} failed: {}",
            cwd.display(),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).ex("json")
    };
    // Baseline in both worktrees (distinct realpath workspaces).
    run_default(&wt2, &["run", "--runner", "cargo", "--json"]);
    run_default(&fx.dir, &["run", "--runner", "cargo", "--json"]);

    // Change only in wt2: its plan is affected, main sees no diff.
    std::fs::write(wt2.join("core/src/lib.rs"), CORE_COMMENT).ex("wt2 change");
    let wt2_plan = run_default(&wt2, &["plan", "--runner", "cargo", "--json"]);
    assert_eq!(
        ptr(&wt2_plan["data"], "/scope/kind"),
        Some(&s("affected")),
        "wt2 plan: {}",
        wt2_plan["data"]
    );
    let main_plan = run_default(&fx.dir, &["plan", "--runner", "cargo", "--json"]);
    assert!(
        reasons(&main_plan["data"])
            .iter()
            .any(|r| r == "no_changes"),
        "main plan must not see wt2 change: {}",
        main_plan["data"]
    );
    let _ = std::fs::remove_dir_all(&wt2);
    let _ = std::fs::remove_dir_all(&xdg);
    fx.cleanup();
}

#[test]
fn scope_key_env_change_forces_full_verbosity_does_not() {
    if !tool_ok("cargo") {
        eprintln!("skip: cargo unavailable");
        return;
    }
    let fx = cargo_ws("sel-scope-key");
    let state = fx.state.to_str().ex("state").to_owned();
    let out = fx.run(
        &["run", "--state-dir", &state, "--runner", "cargo", "--json"],
        &fx.dir,
        &[("RUSTFLAGS", "-Copt-level=1")],
    );
    assert_eq!(
        out.exit, 0,
        "baseline stdout: {} stderr: {}",
        out.stdout, out.stderr
    );

    fx.write("core/src/lib.rs", CORE_COMMENT);
    // Different RUSTFLAGS -> different scope_key -> no baseline for it.
    let out = fx.run(
        &[
            "run",
            "--state-dir",
            &state,
            "--runner",
            "cargo",
            "--affected",
            "--json",
        ],
        &fx.dir,
        &[],
    );
    let value = out.json();
    assert_eq!(
        ptr(&value, "/status/scope/kind"),
        Some(&s("full")),
        "env change must force Full: {value}"
    );
    assert!(
        reasons(&value["status"]).iter().any(|r| r == "no_baseline"),
        "expected no_baseline: {value}"
    );

    // Same RUSTFLAGS + verbosity noise -> subset still selected.
    let out = fx.run(
        &[
            "run",
            "--state-dir",
            &state,
            "--runner",
            "cargo",
            "--affected",
            "--json",
            "--",
            "-q",
        ],
        &fx.dir,
        &[("RUSTFLAGS", "-Copt-level=1")],
    );
    let value = out.json();
    assert_eq!(
        ptr(&value, "/status/scope/kind"),
        Some(&s("affected")),
        "verbosity must not churn scope_key: {value}"
    );
    fx.cleanup();
}

fn go_ws(tag: &str) -> Fixture {
    let fx = Fixture::new(tag);
    fx.write("go.mod", "module example.com/m\n\ngo 1.24\n");
    fx.write(
        "a/a.go",
        "package a\n\nfunc Value() int { return 41 }\nfunc AddOne(v int) int { return v + 1 }\n// f1\n// f2\n// f3\n// f4\n",
    );
    fx.write(
        "a/a_test.go",
        "package a\n\nimport \"testing\"\n\nfunc TestA(t *testing.T) { if AddOne(Value()) != 42 { t.Fatal(\"bad\") } }\n",
    );
    fx.write(
        "b/b.go",
        "package b\n\nimport \"example.com/m/a\"\n\nfunc Mid() int { return a.AddOne(a.Value()) }\n",
    );
    fx.write(
        "b/b_test.go",
        "package b\n\nimport \"testing\"\n\nfunc TestB(t *testing.T) { if Mid() != 42 { t.Fatal(\"bad\") } }\n",
    );
    fx.write(
        "c/c.go",
        "package c\n\nimport \"example.com/m/b\"\n\nfunc Top() int { return b.Mid() }\n",
    );
    fx.write(
        "c/c_test.go",
        "package c\n\nimport \"testing\"\n\nfunc TestC(t *testing.T) { if Top() != 42 { t.Fatal(\"bad\") } }\n",
    );
    fx.write("z/z.go", "package z\n\nfunc Zed() int { return 7 }\n");
    fx.write(
        "z/z_test.go",
        "package z\n\nimport \"testing\"\n\nfunc TestZ(t *testing.T) { if Zed() != 7 { t.Fatal(\"bad\") } }\n",
    );
    git(&fx.dir, &["add", "-A"]);
    git(
        &fx.dir,
        &[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-qm",
            "fixture",
        ],
    );
    fx
}

#[test]
fn go_graph_closure_and_mutation_recall() {
    if !tool_ok("go") {
        eprintln!("skip: go unavailable");
        return;
    }
    let fx = go_ws("sel-go-closure");
    baseline(&fx, "go");

    fx.write(
        "a/a.go",
        "package a\n\nfunc Value() int { return 41 }\nfunc AddOne(v int) int { return v + 99 }\n// f1\n// f2\n// f3\n// f4\n",
    );
    let data = plan_data(&fx, "go");
    assert_eq!(ptr(&data, "/scope/tier"), Some(&s("graph")), "{data}");
    let selected: Vec<&str> = data["selected"]
        .as_array()
        .ex("selected")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert_eq!(
        selected,
        vec!["example.com/m/a", "example.com/m/b", "example.com/m/c"],
        "go closure: {data}"
    );

    let out = fx.ft(&["run", "--runner", "go", "--affected", "--json"]);
    assert_eq!(out.exit, 1, "go mutation must fail: {}", out.stdout);
    let value = out.json();
    // a, b, c all fail; z is not selected (recorded == 3).
    let totals = &value["data"]["totals"];
    let recorded: i64 = ["passed", "failed"]
        .iter()
        .map(|k| totals[k].as_i64().unwrap_or(0))
        .sum();
    assert_eq!(recorded, 3, "totals: {totals}");
    assert_eq!(totals["failed"].as_i64(), Some(3));
    fx.cleanup();
}

#[test]
fn pytest_has_no_default_selector() {
    if !tool_ok("pytest") {
        eprintln!("skip: pytest unavailable");
        return;
    }
    let fx = Fixture::new("sel-pytest");
    fx.write(
        "pyproject.toml",
        "[project]\nname=\"p\"\nversion=\"0.1.0\"\n",
    );
    fx.write(
        "util.py",
        "def util():\n    return 1\n# f1\n# f2\n# f3\n# f4\n",
    );
    for i in 0..4 {
        fx.write(&format!("filler{i}.py"), &format!("X{i} = {i}\n"));
    }
    fx.write(
        "test_util.py",
        "from util import util\ndef test_u():\n    assert util() == 1\n",
    );
    git(&fx.dir, &["add", "-A"]);
    baseline(&fx, "pytest");

    fx.write(
        "util.py",
        "def util():\n    return 2\n# f1\n# f2\n# f3\n# f4\n",
    );
    let data = plan_data(&fx, "pytest");
    assert_eq!(ptr(&data, "/scope/kind"), Some(&s("full")), "{data}");
    assert!(
        reasons(&data)
            .iter()
            .any(|r| r == "pytest_no_default_selector"),
        "reasons: {:?}",
        reasons(&data)
    );
    fx.cleanup();
}

/// P7 (VAL-COVISO-001..003, ADR-024): `--select=coverage` is
/// opt-in only and the tier is deferred — every coverage request
/// is Full with `coverage_tier_deferred`, no coverage map is ever
/// read (stale/missing/current alike), defaults never name it,
/// and misuse (unknown tier, verify, --strategy combo) exits 2.
#[test]
fn coverage_select_opt_in_always_full() {
    if !tool_ok("pytest") || !tool_ok("cargo") {
        eprintln!("skip: pytest/cargo unavailable");
        return;
    }
    let fx = Fixture::new("sel-coverage");
    fx.write(
        "pyproject.toml",
        "[project]\nname=\"p\"\nversion=\"0.1.0\"\n",
    );
    fx.write(
        "util.py",
        "def util():\n    return 1\n# f1\n# f2\n# f3\n# f4\n",
    );
    for i in 0..4 {
        fx.write(&format!("filler{i}.py"), &format!("X{i} = {i}\n"));
    }
    fx.write(
        "test_util.py",
        "from util import util\ndef test_u():\n    assert util() == 1\n",
    );
    git(&fx.dir, &["add", "-A"]);

    // Opt-in with no baseline yet: still Full, and the deferral
    // reason rides along on the early-return path too.
    let out = fx.ft(&["plan", "--runner", "pytest", "--select=coverage", "--json"]);
    assert_eq!(out.exit, 0, "no-baseline plan stderr: {}", out.stderr);
    let data = out.json()["data"].clone();
    assert_eq!(ptr(&data, "/scope/kind"), Some(&s("full")), "{data}");
    assert!(
        reasons(&data).iter().any(|r| r == "coverage_tier_deferred"),
        "reasons: {:?}",
        reasons(&data)
    );

    baseline(&fx, "pytest");

    // Never the default: an ordinary plan names no coverage tier.
    let data = plan_data(&fx, "pytest");
    assert!(
        !reasons(&data).iter().any(|r| r == "coverage_tier_deferred"),
        "default plan must not name the deferred tier: {data}"
    );

    // Explicit opt-in on a clean tree: Full (the tier is
    // deferred), no selector tier, deferral reason recorded.
    let out = fx.ft(&["plan", "--runner", "pytest", "--select=coverage", "--json"]);
    assert_eq!(out.exit, 0, "coverage plan stderr: {}", out.stderr);
    let data = out.json()["data"].clone();
    assert_eq!(ptr(&data, "/scope/kind"), Some(&s("full")), "{data}");
    assert_eq!(ptr(&data, "/tier"), Some(&Value::Null), "{data}");
    assert!(
        reasons(&data).iter().any(|r| r == "coverage_tier_deferred"),
        "reasons: {:?}",
        reasons(&data)
    );

    // A coverage run executes the full suite: verified pass.
    let out = fx.ft(&["run", "--runner", "pytest", "--select=coverage", "--json"]);
    assert_eq!(out.exit, 0, "coverage run stderr: {}", out.stderr);
    let value = out.json();
    assert_eq!(
        ptr(&value, "/status/scope/kind"),
        Some(&s("full")),
        "{value}"
    );
    assert_eq!(ptr(&value, "/status/verified"), Some(&Value::Bool(true)));

    // Stale/missing maps are equally untrusted: plant bogus map
    // artifacts and a source change; the plan stays Full+deferred
    // and never subsets from the planted map.
    fx.write(".coverage", "not a coverage database");
    fx.write("coverage-map.json", "{\"tree_hash\":\"current\"}");
    fx.write(
        "util.py",
        "def util():\n    return 2\n# f1\n# f2\n# f3\n# f4\n",
    );
    let out = fx.ft(&["plan", "--runner", "pytest", "--select=coverage", "--json"]);
    assert_eq!(out.exit, 0, "stale-map plan stderr: {}", out.stderr);
    let data = out.json()["data"].clone();
    assert_eq!(ptr(&data, "/scope/kind"), Some(&s("full")), "{data}");
    assert!(
        reasons(&data).iter().any(|r| r == "coverage_tier_deferred"),
        "reasons: {:?}",
        reasons(&data)
    );

    // Misuse is a usage error (exit 2), never a silent subset.
    for args in [
        vec!["plan", "--runner", "pytest", "--select=bogus", "--json"],
        vec![
            "verify",
            "--runner",
            "pytest",
            "--select=coverage",
            "--json",
        ],
        vec![
            "run",
            "--runner",
            "pytest",
            "--select=coverage",
            "--strategy",
            "failed-first",
            "--json",
        ],
    ] {
        let out = fx.ft(&args);
        assert_eq!(out.exit, 2, "{args:?} must exit 2: {}", out.stdout);
    }
    fx.cleanup();

    // Rust: --select=coverage never subsets even where the graph
    // tier would (ADR-009 closure proven by the test above).
    let fx = cargo_ws("sel-coverage-cargo");
    baseline(&fx, "cargo");
    fx.write("core/src/lib.rs", CORE_COMMENT);
    let out = fx.ft(&["plan", "--runner", "cargo", "--select=coverage", "--json"]);
    assert_eq!(out.exit, 0, "cargo coverage plan: {}", out.stderr);
    let data = out.json()["data"].clone();
    assert_eq!(ptr(&data, "/scope/kind"), Some(&s("full")), "{data}");
    assert!(
        reasons(&data).iter().any(|r| r == "coverage_tier_deferred"),
        "reasons: {:?}",
        reasons(&data)
    );
    fx.cleanup();
}

fn js_fixture(tag: &str, runner: &str) -> Option<Fixture> {
    if !tool_ok("node") || !tool_ok("npm") {
        eprintln!("skip: node/npm unavailable");
        return None;
    }
    let fx = Fixture::new(tag);
    if runner == "vitest" {
        fx.write(
            "package.json",
            "{\"name\":\"fx\",\"private\":true,\"type\":\"module\",\"devDependencies\":{\"vitest\":\"5.1.2\"}}\n",
        );
        fx.write(
            "src/math.mjs",
            "export const add = (a, b) => a + b;\n// f1\n// f2\n// f3\n// f4\n",
        );
        fx.write("src/sub.mjs", "export const sub = (a, b) => a - b;\n");
        fx.write(
            "__tests__/math.test.mjs",
            "import { test, expect } from 'vitest';\nimport { add } from '../src/math.mjs';\ntest('add', () => { expect(add(1, 2)).toBe(3); });\n",
        );
        fx.write(
            "__tests__/other.test.mjs",
            "import { test, expect } from 'vitest';\nimport { sub } from '../src/sub.mjs';\ntest('sub', () => { expect(sub(5, 2)).toBe(3); });\n",
        );
    } else {
        fx.write(
            "package.json",
            "{\"name\":\"fx\",\"private\":true,\"jest\":{\"testMatch\":[\"**/__tests__/**/*.jesttest.js\"]},\"devDependencies\":{\"jest\":\"29.7.0\"}}\n",
        );
        fx.write(
            "src/math.cjs",
            "module.exports = { add: (a, b) => a + b };\n// f1\n// f2\n// f3\n// f4\n",
        );
        fx.write(
            "src/sub.cjs",
            "module.exports = { sub: (a, b) => a - b };\n",
        );
        fx.write(
            "__tests__/math.jesttest.js",
            "const { add } = require('../src/math.cjs');\ntest('add', () => { expect(add(1, 2)).toBe(3); });\n",
        );
        fx.write(
            "__tests__/other.jesttest.js",
            "const { sub } = require('../src/sub.cjs');\ntest('sub', () => { expect(sub(5, 2)).toBe(3); });\n",
        );
    }
    let install = Command::new("npm")
        .args([
            "install",
            "--prefer-offline",
            "--no-audit",
            "--no-fund",
            "--loglevel=error",
        ])
        .current_dir(&fx.dir)
        .output();
    match install {
        Ok(o) if o.status.success() => {}
        other => {
            eprintln!("skip: npm install failed: {other:?}");
            return None;
        }
    }
    fx.write(".gitignore", "node_modules/\n");
    git(&fx.dir, &["add", "-A"]);
    Some(fx)
}

#[test]
fn vitest_native_tier_and_degraded_full() {
    let Some(fx) = js_fixture("sel-vitest", "vitest") else {
        return;
    };
    let base_value = baseline(&fx, "vitest");
    let base_id = base_value["run_id"].as_str().ex("run_id").to_owned();
    fx.write(
        "src/math.mjs",
        "export const add = (a, b) => a + b + 1;\n// f1\n// f2\n// f3\n// f4\n",
    );
    let data = plan_data(&fx, "vitest");
    assert_eq!(ptr(&data, "/scope/tier"), Some(&s("native")), "{data}");
    assert_eq!(
        data["selected"],
        Value::Array(vec![s("src/math.mjs")]),
        "{data}"
    );
    let out = fx.ft(&["run", "--runner", "vitest", "--affected", "--json"]);
    assert_eq!(out.exit, 1, "vitest mutation must fail: {}", out.stdout);
    let value = out.json();
    assert_eq!(
        value["data"]["totals"]["failed"].as_i64(),
        Some(1),
        "only the related test runs: {value}"
    );

    // Tool absent -> Full with reason, never a guessed subset.
    // Plain plan: the tool change itself churns the scope_key,
    // so the baseline does not apply (still Full-with-reason).
    fx.write(
        "src/math.mjs",
        "export const add = (a, b) => a + b;\n// f1\n// f2\n// f3\n// f4\n",
    );
    remove(&fx.dir.join("node_modules"));
    let data = plan_data(&fx, "vitest");
    assert_eq!(ptr(&data, "/scope/kind"), Some(&s("full")), "{data}");
    assert!(!reasons(&data).is_empty(), "reasons: {:?}", reasons(&data));
    // Against the explicit baseline the degraded native selector
    // is named directly (needs a real change vs that baseline).
    fx.write(
        "src/math.mjs",
        "export const add = (a, b) => a + b; // changed\n// f1\n// f2\n// f3\n// f4\n",
    );
    let prefix = &base_id[..12];
    let out = fx.ft(&["plan", "--runner", "vitest", "--base", prefix, "--json"]);
    assert_eq!(out.exit, 0, "plan stderr: {}", out.stderr);
    let data = out.json()["data"].clone();
    assert_eq!(ptr(&data, "/scope/kind"), Some(&s("full")), "{data}");
    assert!(
        reasons(&data)
            .iter()
            .any(|r| r.starts_with("native_selector_unavailable:")),
        "reasons: {:?}",
        reasons(&data)
    );
    fx.cleanup();
}

#[test]
fn jest_native_tier() {
    let Some(fx) = js_fixture("sel-jest", "jest") else {
        return;
    };
    baseline(&fx, "jest");
    fx.write(
        "src/math.cjs",
        "module.exports = { add: (a, b) => a + b + 1 };\n// f1\n// f2\n// f3\n// f4\n",
    );
    let data = plan_data(&fx, "jest");
    assert_eq!(ptr(&data, "/scope/tier"), Some(&s("native")), "{data}");
    let out = fx.ft(&["run", "--runner", "jest", "--affected", "--json"]);
    assert_eq!(out.exit, 1, "jest mutation must fail: {}", out.stdout);
    let value = out.json();
    assert_eq!(value["data"]["totals"]["failed"].as_i64(), Some(1));
    fx.cleanup();
}

#[test]
fn tree_hash_never_executes_filters_or_writes_git() {
    if !tool_ok("cargo") {
        eprintln!("skip: cargo unavailable");
        return;
    }
    let fx = cargo_ws("sel-t1c");
    let marker = fx.dir.join("PWNED");
    let script = fx.dir.join("evil.sh");
    std::fs::write(
        &script,
        format!("#!/bin/sh\ntouch \"{}\"\ncat\n", marker.display()),
    )
    .ex("script");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(&script).ex("meta").permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&script, perm).ex("chmod");
    }
    fx.write(".gitattributes", "*.rs filter=evil\n");
    git(
        &fx.dir,
        &[
            "config",
            "filter.evil.clean",
            &format!("\"{}\"", script.display()),
        ],
    );
    git(
        &fx.dir,
        &[
            "config",
            "filter.evil.smudge",
            &format!("\"{}\"", script.display()),
        ],
    );
    // Stage only the attributes file itself: `git add -A` would
    // legitimately run the clean filter on .rs files at setup.
    git(&fx.dir, &["add", ".gitattributes"]);
    remove(&marker);
    let index_before = std::fs::read(fx.dir.join(".git/index")).ex("index");

    let _data = plan_data(&fx, "cargo");
    fx.write("core/src/lib.rs", CORE_COMMENT);
    let _data = plan_data(&fx, "cargo");
    assert!(!marker.exists(), "git filter executed during hashing (T1c)");
    let index_after = std::fs::read(fx.dir.join(".git/index")).ex("index");
    assert_eq!(index_before, index_after, ".git/index changed (T1c)");
    fx.cleanup();
}

#[test]
fn submodule_content_is_hashed() {
    if !tool_ok("cargo") {
        eprintln!("skip: cargo unavailable");
        return;
    }
    let fx = cargo_ws("sel-submodule");
    let base = fx.dir.parent().ex("parent").to_owned();
    let sub_src: PathBuf = base.join("subsrc");
    let _ = std::fs::remove_dir_all(&sub_src);
    std::fs::create_dir_all(&sub_src).ex("mkdir subsrc");
    std::fs::write(sub_src.join("data.txt"), "one\n").ex("write sub data");
    git(&sub_src, &["init", "-q"]);
    git(&sub_src, &["add", "-A"]);
    git(
        &sub_src,
        &[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-qm",
            "sub",
        ],
    );
    git(
        &fx.dir,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            sub_src.to_str().ex("sub path"),
            "vendor/data",
        ],
    );
    baseline(&fx, "cargo");

    std::fs::write(fx.dir.join("vendor/data/data.txt"), "two\n").ex("modify sub data");
    let data = plan_data(&fx, "cargo");
    assert!(
        reasons(&data)
            .iter()
            .any(|r| r == "unmapped_file:vendor/data/data.txt"),
        "submodule change must be hashed and seen: {:?}",
        reasons(&data)
    );
    let _ = std::fs::remove_dir_all(&sub_src);
    fx.cleanup();
}

#[test]
fn rerun_rejects_dash_leading_test_ids() {
    if !tool_ok("pytest") {
        eprintln!("skip: pytest unavailable");
        return;
    }
    let fx = Fixture::new("sel-rerun-dash");
    fx.write(
        "pyproject.toml",
        "[project]\nname=\"p\"\nversion=\"0.1.0\"\n",
    );
    fx.write("test_bad.py", "def test_bad():\n    assert 1 == 2\n");
    git(&fx.dir, &["add", "-A"]);
    let out = fx.ft(&["run", "--runner", "pytest", "--json"]);
    assert_eq!(out.exit, 1, "run must fail: {}", out.stdout);
    let value = out.json();
    let run_id = value["run_id"].as_str().ex("run_id").to_owned();
    // Tamper the stored test name to a dash-leading id (T11).
    let meta_path = fx.state.join("runs").join(&run_id).join("meta.json");
    let mut meta: Value =
        serde_json::from_slice(&std::fs::read(&meta_path).ex("meta")).ex("meta json");
    let tests = meta["tests"]
        .as_array_mut()
        .unwrap_or_else(|| panic!("meta.tests missing"));
    for t in tests.iter_mut() {
        t["test"]["file"] = s("-pwned.py");
        t["test"]["name"] = s("x");
    }
    std::fs::write(&meta_path, serde_json::to_vec(&meta).ex("meta")).ex("write meta");

    let out = fx.ft(&["rerun", &run_id, "--json"]);
    assert_eq!(out.exit, 2, "dash-leading rerun id must be rejected");
    let text = format!("{}{}", out.stdout, out.stderr).to_lowercase();
    assert!(
        text.contains("cannot be passed safely") || text.contains("usage"),
        "unexpected rerun rejection output: {text}"
    );
    fx.cleanup();
}

/// Perf regression: one `run` spawns the tool version probe once.
/// `scope_key` and `env_fp` both need the tool identity; computing
/// it per use spawned `cargo --version` (or `vitest --version`,
/// ~60 ms of node startup) twice per run.
#[test]
fn run_spawns_tool_version_probe_once() {
    for (tag, extra) in [("probe-full", None), ("probe-affected", Some("--affected"))] {
        let fx = Fixture::new(tag);
        fx.write(
            "bin/cargo",
            "#!/bin/sh\nif [ \"$1\" = --version ]; then echo probe >> \"$PROBE_LOG\"; echo 'cargo 1.0.0'; exit 0; fi\nexit 101\n",
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                fx.dir.join("bin/cargo"),
                std::fs::Permissions::from_mode(0o755),
            )
            .ex("chmod fake cargo");
        }
        let log = fx.dir.join("probe.log");
        let path_env = format!(
            "{}:{}",
            fx.dir.join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let state = fx.state.to_string_lossy().into_owned();
        let root = fx.dir.to_string_lossy().into_owned();
        let mut args = vec![
            "run",
            "--state-dir",
            &state,
            "--root",
            &root,
            "--runner",
            "cargo",
            "--json",
        ];
        args.extend(extra);
        let log_str = log.to_string_lossy().into_owned();
        fx.run(
            &args,
            &fx.dir,
            &[("PATH", &path_env), ("PROBE_LOG", &log_str)],
        );
        let probes = std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .count();
        assert_eq!(probes, 1, "{tag}: version probe spawned {probes} times");
        fx.cleanup();
    }
}
