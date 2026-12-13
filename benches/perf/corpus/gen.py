#!/usr/bin/env python3
"""Generate S/M/L synthetic fixtures for cargo, vitest, pytest, and go in /tmp/perf-corpus/."""
import argparse
import os
import pathlib
import shutil
import subprocess

SCALES = {
    "S": {"crates": 3, "tests_per": 10},    # 30 tests
    "M": {"crates": 10, "tests_per": 20},   # 200 tests
    "L": {"crates": 25, "tests_per": 40},   # 1000 tests
}


def git_init(d: pathlib.Path):
    # Real repos ignore build output; without this the manifest walk hashes
    # target/ and node_modules/ on every warm hit (cargo-L: 97 ms vs ~5 ms).
    (d / ".gitignore").write_text("target/\nnode_modules\n__pycache__/\n.pytest_cache/\n")
    for cmd in (
        ["git", "init", "-q"],
        ["git", "config", "user.email", "bench@example.invalid"],
        ["git", "config", "user.name", "bench"],
        ["git", "add", "-A"],
        ["git", "commit", "-qm", "initial"],
    ):
        subprocess.run(cmd, cwd=d, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def gen_cargo(root: pathlib.Path, scale: str):
    cfg = SCALES[scale]
    n_crates = cfg["crates"]
    n_tests = cfg["tests_per"]
    if root.exists():
        shutil.rmtree(root)
    root.mkdir(parents=True)

    members = ["core_lib"] + [f"leaf_{i}" for i in range(n_crates)]
    (root / "Cargo.toml").write_text(
        "[workspace]\nresolver = \"2\"\nmembers = [\n"
        + "".join(f'  "{m}",\n' for m in members)
        + "]\n"
    )

    # Core crate
    core_dir = root / "core_lib" / "src"
    core_dir.mkdir(parents=True)
    (root / "core_lib" / "Cargo.toml").write_text(
        '[package]\nname = "core_lib"\nversion = "0.1.0"\nedition = "2021"\n'
    )
    (core_dir / "lib.rs").write_text("pub fn add(a: i32, b: i32) -> i32 { a + b }\n")

    # Leaf crates depending on core_lib
    for i in range(n_crates):
        ldir = root / f"leaf_{i}" / "src"
        ldir.mkdir(parents=True)
        (root / f"leaf_{i}" / "Cargo.toml").write_text(
            f'[package]\nname = "leaf_{i}"\nversion = "0.1.0"\nedition = "2021"\n'
            '[dependencies]\ncore_lib = { path = "../core_lib" }\n'
        )
        tests = "\n".join(
            f"    #[test]\n    fn test_{i}_{j}() {{ assert_eq!(core_lib::add({i}, {j}), {i + j}); }}"
            for j in range(n_tests)
        )
        (ldir / "lib.rs").write_text(
            f"pub fn mul_{i}(a: i32, b: i32) -> i32 {{ a * b }}\n"
            f"#[cfg(test)]\nmod tests {{\n{tests}\n}}\n"
        )
    git_init(root)


def gen_pytest(root: pathlib.Path, scale: str):
    cfg = SCALES[scale]
    n_files = cfg["crates"]
    n_tests = cfg["tests_per"]
    if root.exists():
        shutil.rmtree(root)
    (root / "src").mkdir(parents=True)
    (root / "tests").mkdir(parents=True)
    (root / "src" / "__init__.py").write_text("")
    (root / "src" / "core.py").write_text("def add(a, b):\n    return a + b\n")
    for i in range(n_files):
        (root / "src" / f"mod_{i}.py").write_text(
            "from src.core import add\ndef f(x):\n    return add(x, 1)\n"
        )
        tests = "\n".join(
            f"def test_{i}_{j}():\n    assert f({j}) == {j + 1}\n"
            for j in range(n_tests)
        )
        (root / "tests" / f"test_mod_{i}.py").write_text(
            f"from src.mod_{i} import f\n\n{tests}"
        )
    git_init(root)


def gen_go(root: pathlib.Path, scale: str):
    cfg = SCALES[scale]
    n_pkgs = cfg["crates"]
    n_tests = cfg["tests_per"]
    if root.exists():
        shutil.rmtree(root)
    root.mkdir(parents=True)
    (root / "go.mod").write_text("module example.com/perf\n\ngo 1.21\n")
    (root / "core").mkdir()
    (root / "core" / "core.go").write_text("package core\nfunc Add(a, b int) int { return a + b }\n")
    for i in range(n_pkgs):
        pdir = root / f"pkg{i}"
        pdir.mkdir()
        (pdir / f"pkg{i}.go").write_text(
            f'package pkg{i}\nimport "example.com/perf/core"\nfunc F(x int) int {{ return core.Add(x, {i}) }}\n'
        )
        tests = "\n".join(
            f'func Test_{i}_{j}(t *testing.T) {{ if F({j}) != {i + j} {{ t.Fatal("bad") }} }}'
            for j in range(n_tests)
        )
        (pdir / f"pkg{i}_test.go").write_text(
            f'package pkg{i}\nimport "testing"\n{tests}\n'
        )
    git_init(root)


def gen_vitest(root: pathlib.Path, scale: str, vitest_src: pathlib.Path | None):
    cfg = SCALES[scale]
    n_files = cfg["crates"]
    n_tests = cfg["tests_per"]
    if root.exists():
        shutil.rmtree(root)
    (root / "src").mkdir(parents=True)
    (root / "tests").mkdir(parents=True)
    (root / "package.json").write_text(
        '{"name":"perf-vitest","private":true,"type":"module","scripts":{"test":"vitest run"},"devDependencies":{"vitest":"^5.1.2"}}\n'
    )
    (root / "src" / "core.mjs").write_text("export function add(a, b) { return a + b; }\n")
    for i in range(n_files):
        (root / "src" / f"mod_{i}.mjs").write_text(
            f"import {{ add }} from './core.mjs';\nexport function f(x) {{ return add(x, {i}); }}\n"
        )
        tests = "\n".join(
            f"  it('t_{i}_{j}', () => {{ expect(f({j})).toBe({i + j}); }});"
            for j in range(n_tests)
        )
        (root / "tests" / f"mod_{i}.test.mjs").write_text(
            f"import {{ describe, it, expect }} from 'vitest';\n"
            f"import {{ f }} from '../src/mod_{i}.mjs';\n"
            f"describe('mod_{i}', () => {{\n{tests}\n}});\n"
        )
    if vitest_src and (vitest_src / "node_modules").exists():
        os.symlink(vitest_src / "node_modules", root / "node_modules")
    git_init(root)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", default="/tmp/perf-corpus/synthetic")
    ap.add_argument("--vitest-nm", default="/tmp/ftb/va", help="Dir with node_modules for vitest")
    args = ap.parse_args()
    out = pathlib.Path(args.out)
    vnm = pathlib.Path(args.vitest_nm) if args.vitest_nm else None
    for scale in ("S", "M", "L"):
        gen_cargo(out / f"cargo-{scale}", scale)
        gen_pytest(out / f"pytest-{scale}", scale)
        gen_go(out / f"go-{scale}", scale)
        gen_vitest(out / f"vitest-{scale}", scale, vnm)
    print(f"Generated S/M/L fixtures in {out}")


if __name__ == "__main__":
    main()
