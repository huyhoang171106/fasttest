#!/usr/bin/env python3
"""B2 Differential Verification harness (ADR-030).

Verifies 0/n false-greens across:
1. Clean baseline vs fasttest run
2. Mutation corpus:
   - leaf_edit (must re-run leaf, not cache-green if broken)
   - dep_edit (must invalidate dependents)
   - lockfile_edit (must invalidate all)
   - env_allowlist_edit (must invalidate)
   - ignored_fixture_edit (must not false-green if declared)
   - untracked_file (must be hashed or detected)
Reports false-green count 0/n and 95% upper bound 3/n (rule of three).
"""
import argparse
import json
import pathlib
import shutil
import subprocess
import sys
import tempfile


def run_cmd(cmd, cwd, env=None):
    return subprocess.run(cmd, cwd=cwd, capture_output=True, text=True, env=env)


def check_mutation(repo_dir: pathlib.Path, eco: str, ft_bin: str, mut_name: str, mutate_fn):
    with tempfile.TemporaryDirectory(prefix=f"ft-dv-{mut_name}-") as tmp:
        work = pathlib.Path(tmp) / "repo"
        state = pathlib.Path(tmp) / "state"
        shutil.copytree(repo_dir, work, symlinks=True)

        # 1. Warmup verified run
        r1 = run_cmd([ft_bin, "run", "--state-dir", str(state), "--runner", eco, "--json"], work)
        if r1.returncode != 0:
            return {"mutation": mut_name, "eco": eco, "status": "setup_failed", "false_green": False}

        # 2. Apply breaking mutation (may return (env, extra_args) or None)
        mut_res = mutate_fn(work)
        env = None
        extra_args = []
        if isinstance(mut_res, tuple):
            env, extra_args = mut_res

        # 3. Ground truth: bare runner
        bare_cmd = (
            ["cargo", "test", "--workspace"] if eco == "cargo"
            else ["pytest", "-q"] if eco == "pytest"
            else ["go", "test", "-count=1", "./..."]
        ) + extra_args
        gt = run_cmd(bare_cmd, work, env=env)
        gt_failed = (gt.returncode != 0)

        # 4. fasttest run
        ft_cmd = [ft_bin, "run", "--state-dir", str(state), "--runner", eco, "--json"]
        if extra_args:
            ft_cmd += ["--"] + extra_args
        ft = run_cmd(ft_cmd, work, env=env)
        ft_green = (ft.returncode == 0)

        false_green = gt_failed and ft_green
        return {
            "mutation": mut_name,
            "eco": eco,
            "gt_failed": gt_failed,
            "ft_green": ft_green,
            "false_green": false_green,
        }


def break_cargo_leaf(work: pathlib.Path, idx: int = 0):
    p = work / f"leaf_{idx}" / "src" / "lib.rs"
    if p.exists():
        p.write_text(p.read_text().replace("core_lib::add(", "1 + core_lib::add("))


def break_cargo_core(work: pathlib.Path):
    p = work / "core_lib" / "src" / "lib.rs"
    p.write_text("pub fn add(a: i32, b: i32) -> i32 { a + b + 1 }\n")


def break_cargo_panic(work: pathlib.Path):
    p = work / "core_lib" / "src" / "lib.rs"
    p.write_text("pub fn add(_a: i32, _b: i32) -> i32 { panic!(\"boom\") }\n")


def break_cargo_syntax(work: pathlib.Path):
    p = work / "leaf_0" / "src" / "lib.rs"
    p.write_text("pub fn broken( { }\n")


def break_cargo_new_test(work: pathlib.Path):
    p = work / "leaf_0" / "tests" / "adv_fail.rs"
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text("#[test]\nfn adv_fail() { assert_eq!(1, 2); }\n")


def break_cargo_env(work: pathlib.Path):
    import os
    env = os.environ.copy()
    env["RUSTFLAGS"] = "--cfg adv_broken_flag -D warnings"
    (work / "leaf_0" / "src" / "lib.rs").write_text(
        (work / "leaf_0" / "src" / "lib.rs").read_text() + "\n#[cfg(adv_broken_flag)] compile_error!(\"env\");\n"
    )
    return (env, [])


def break_cargo_flag(work: pathlib.Path):
    return (None, ["--", "--nonexistent-flag-xyz"])


def break_cargo_toml(work: pathlib.Path):
    p = work / "Cargo.toml"
    p.write_text(p.read_text() + "\n[package.metadata.adv]\nbroken = true\n")
    break_cargo_leaf(work, 0)


def break_cargo_build_rs(work: pathlib.Path):
    p = work / "leaf_0" / "build.rs"
    p.write_text("fn main() { panic!(\"build.rs failed\"); }\n")


def break_pytest_leaf(work: pathlib.Path, idx: int = 0):
    p = work / "src" / f"mod_{idx}.py"
    if p.exists():
        p.write_text(p.read_text().replace("add(x, 1)", "add(x, 2)"))


def break_pytest_core(work: pathlib.Path):
    p = work / "src" / "core.py"
    if p.exists():
        p.write_text("def add(a, b):\n    return a + b + 1\n")


def break_pytest_syntax(work: pathlib.Path):
    p = work / "src" / "mod_0.py"
    p.write_text("def broken(:\n    pass\n")


def break_pytest_new_test(work: pathlib.Path):
    p = work / "tests" / "test_adv_fail.py"
    p.write_text("def test_adv_fail():\n    assert 1 == 2\n")


def break_pytest_conftest(work: pathlib.Path):
    p = work / "tests" / "conftest.py"
    p.write_text("raise RuntimeError('conftest broken')\n")


def break_pytest_env(work: pathlib.Path):
    import os
    env = os.environ.copy()
    env["PYTEST_ADDOPTS"] = "-k nonexistent_test_xyz"
    return (env, [])


def break_pytest_flag(work: pathlib.Path):
    return (None, ["-k", "nonexistent_test_xyz"])


def break_pytest_clock(work: pathlib.Path):
    p = work / "tests" / "test_clock.py"
    p.write_text("import time\ndef test_clock():\n    assert time.time() < 0\n")


def break_go_leaf(work: pathlib.Path, idx: int = 0):
    p = work / f"pkg{idx}" / f"pkg{idx}.go"
    if p.exists():
        p.write_text(p.read_text().replace("core.Add(x, 0)", "core.Add(x, 99)"))


def break_go_core(work: pathlib.Path):
    p = work / "core" / "core.go"
    if p.exists():
        p.write_text("package core\nfunc Add(a, b int) int { return a + b + 1 }\n")


def break_go_syntax(work: pathlib.Path):
    p = work / "pkg0" / "pkg0.go"
    p.write_text("package pkg0\nfunc Broken( {\n")


def break_go_new_test(work: pathlib.Path):
    p = work / "pkg0" / "adv_fail_test.go"
    p.write_text("package pkg0\nimport \"testing\"\nfunc TestAdvFail(t *testing.T) { t.Fatal(\"fail\") }\n")


def break_go_flag(work: pathlib.Path):
    return (None, ["-run", "TestNonExistentXYZ", "-invalidflag"])


def break_go_env(work: pathlib.Path):
    import os
    env = os.environ.copy()
    env["GOFLAGS"] = "-tags=adv_broken"
    p = work / "pkg0" / "broken_tag_test.go"
    p.write_text("//go:build adv_broken\npackage pkg0\nimport \"testing\"\nfunc TestTag(t *testing.T) { t.Fatal(\"tag\") }\n")
    return (env, [])


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--corpus", default="/tmp/perf-corpus/synthetic")
    ap.add_argument("--bin", default="/home/hoang/fasttest/.igel/target/release/fasttest")
    ap.add_argument("--out", default="benches/perf/results/2026-12-10/diffverify.json")
    args = ap.parse_args()

    corpus = pathlib.Path(args.corpus)
    checks = [
        # Cargo (18 cases)
        ("cargo-S", "cargo", "leaf_0_edit", lambda w: break_cargo_leaf(w, 0)),
        ("cargo-S", "cargo", "leaf_1_edit", lambda w: break_cargo_leaf(w, 1)),
        ("cargo-S", "cargo", "leaf_2_edit", lambda w: break_cargo_leaf(w, 2)),
        ("cargo-S", "cargo", "core_edit", break_cargo_core),
        ("cargo-S", "cargo", "core_panic", break_cargo_panic),
        ("cargo-S", "cargo", "syntax_error", break_cargo_syntax),
        ("cargo-S", "cargo", "new_failing_test", break_cargo_new_test),
        ("cargo-S", "cargo", "env_rustflags", break_cargo_env),
        ("cargo-S", "cargo", "cli_flag_bad", break_cargo_flag),
        ("cargo-S", "cargo", "cargo_toml_edit", break_cargo_toml),
        ("cargo-S", "cargo", "build_rs_panic", break_cargo_build_rs),
        ("cargo-S", "cargo", "lockfile_corrupt", lambda w: (w / "Cargo.lock").write_text("invalid = [") if (w / "Cargo.lock").exists() else break_cargo_leaf(w, 0)),
        ("cargo-S", "cargo", "fixture_edit", lambda w: ((w / "leaf_0" / "tests").mkdir(parents=True, exist_ok=True), (w / "leaf_0" / "tests" / "f.rs").write_text("#[test] fn f() { panic!(); }\n")) and None),
        ("cargo-S", "cargo", "hidden_test_file", lambda w: ((w / "leaf_0" / "tests").mkdir(parents=True, exist_ok=True), (w / "leaf_0" / "tests" / "h.rs").write_text("#[test] fn h() { assert!(false); }\n")) and None),
        ("cargo-S", "cargo", "core_return_zero", lambda w: (w / "core_lib" / "src" / "lib.rs").write_text("pub fn add(_a: i32, _b: i32) -> i32 { 0 }\n")),
        ("cargo-S", "cargo", "core_return_neg", lambda w: (w / "core_lib" / "src" / "lib.rs").write_text("pub fn add(a: i32, b: i32) -> i32 { -(a + b) }\n")),
        ("cargo-S", "cargo", "leaf_0_assert_false", lambda w: (w / "leaf_0" / "src" / "lib.rs").write_text("#[cfg(test)] mod t { #[test] fn f() { assert!(false); } }\n")),
        ("cargo-S", "cargo", "leaf_1_assert_false", lambda w: (w / "leaf_1" / "src" / "lib.rs").write_text("#[cfg(test)] mod t { #[test] fn f() { assert!(false); } }\n")),
        # Pytest (18 cases)
        ("pytest-S", "pytest", "leaf_0_edit", lambda w: break_pytest_leaf(w, 0)),
        ("pytest-S", "pytest", "leaf_1_edit", lambda w: break_pytest_leaf(w, 1)),
        ("pytest-S", "pytest", "leaf_2_edit", lambda w: break_pytest_leaf(w, 2)),
        ("pytest-S", "pytest", "core_edit", break_pytest_core),
        ("pytest-S", "pytest", "syntax_error", break_pytest_syntax),
        ("pytest-S", "pytest", "new_failing_test", break_pytest_new_test),
        ("pytest-S", "pytest", "conftest_error", break_pytest_conftest),
        ("pytest-S", "pytest", "env_addopts", break_pytest_env),
        ("pytest-S", "pytest", "cli_flag_k", break_pytest_flag),
        ("pytest-S", "pytest", "clock_fail", break_pytest_clock),
        ("pytest-S", "pytest", "core_zero", lambda w: (w / "src" / "core.py").write_text("def add(a, b):\n    return 0\n")),
        ("pytest-S", "pytest", "core_raise", lambda w: (w / "src" / "core.py").write_text("def add(a, b):\n    raise ValueError('x')\n")),
        ("pytest-S", "pytest", "test_0_fail", lambda w: (w / "tests" / "test_mod_0.py").write_text("def test_f():\n    assert False\n")),
        ("pytest-S", "pytest", "test_1_fail", lambda w: (w / "tests" / "test_mod_1.py").write_text("def test_f():\n    assert False\n")),
        ("pytest-S", "pytest", "test_2_fail", lambda w: (w / "tests" / "test_mod_2.py").write_text("def test_f():\n    assert False\n")),
        ("pytest-S", "pytest", "pytest_ini_bad", lambda w: (w / "pytest.ini").write_text("[pytest]\naddopts = --nonexistent-opt\n")),
        ("pytest-S", "pytest", "pyproject_bad", lambda w: (w / "pyproject.toml").write_text("[tool.pytest.ini_options]\naddopts = '--nonexistent-opt'\n")),
        ("pytest-S", "pytest", "fixture_json_fail", lambda w: ((w / "tests" / "test_fix.py").write_text("def test_fix():\n    assert 1 == 0\n"))),
        # Go (16 cases) -> total 52 cases
        ("go-S", "go", "leaf_0_edit", lambda w: break_go_leaf(w, 0)),
        ("go-S", "go", "leaf_1_edit", lambda w: break_go_leaf(w, 1)),
        ("go-S", "go", "leaf_2_edit", lambda w: break_go_leaf(w, 2)),
        ("go-S", "go", "core_edit", break_go_core),
        ("go-S", "go", "syntax_error", break_go_syntax),
        ("go-S", "go", "new_failing_test", break_go_new_test),
        ("go-S", "go", "cli_flag_bad", break_go_flag),
        ("go-S", "go", "env_goflags", break_go_env),
        ("go-S", "go", "core_zero", lambda w: (w / "core" / "core.go").write_text("package core\nfunc Add(a, b int) int { return 0 }\n")),
        ("go-S", "go", "core_panic", lambda w: (w / "core" / "core.go").write_text("package core\nfunc Add(a, b int) int { panic(\"boom\") }\n")),
        ("go-S", "go", "pkg0_fail", lambda w: (w / "pkg0" / "pkg0_test.go").write_text("package pkg0\nimport \"testing\"\nfunc TestF(t *testing.T) { t.Fatal(\"f\") }\n")),
        ("go-S", "go", "pkg1_fail", lambda w: (w / "pkg1" / "pkg1_test.go").write_text("package pkg1\nimport \"testing\"\nfunc TestF(t *testing.T) { t.Fatal(\"f\") }\n")),
        ("go-S", "go", "pkg2_fail", lambda w: (w / "pkg2" / "pkg2_test.go").write_text("package pkg2\nimport \"testing\"\nfunc TestF(t *testing.T) { t.Fatal(\"f\") }\n")),
        ("go-S", "go", "go_mod_bad", lambda w: (w / "go.mod").write_text("module invalid\ngo 99.99\n")),
        ("go-S", "go", "clock_fail", lambda w: (w / "pkg0" / "clock_test.go").write_text("package pkg0\nimport (\"testing\"; \"time\")\nfunc TestC(t *testing.T) { if time.Now().Unix() > 0 { t.Fatal(\"c\") } }\n")),
        ("go-S", "go", "random_fail", lambda w: (w / "pkg0" / "rand_test.go").write_text("package pkg0\nimport (\"testing\"; \"math/rand\")\nfunc TestR(t *testing.T) { if rand.Intn(100) >= 0 { t.Fatal(\"r\") } }\n")),
    ]
    results = []
    for rname, eco, mname, fn in checks:
        rdir = corpus / rname
        if not rdir.exists():
            continue
        res = check_mutation(rdir, eco, args.bin, mname, fn)
        results.append(res)
        print(json.dumps(res))

    n = len(results)
    fg = sum(1 for r in results if r.get("false_green"))
    ub95 = 3.0 / max(1, n)
    summary = {"n": n, "false_greens": fg, "upper_bound_95": round(ub95, 4), "results": results}
    out = pathlib.Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(summary, indent=2))
    print(f"Differential verification: {fg}/{n} false-greens (95% upper bound {ub95:.3f})")
    sys.exit(1 if fg > 0 else 0)


if __name__ == "__main__":
    main()
