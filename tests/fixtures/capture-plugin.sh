#!/usr/bin/env bash
# Capture P5 reporter-plugin fixtures (ADR-017, VAL-PLUGIN-001..003)
# from REAL runners, driven through the built fasttest binary with
# --plugin (the binary materializes the stock reporters and runs
# the suite; raw.stdout/raw.stderr + stored artifacts are copied
# from the run dir). Same layout rules as capture-pyjs.sh:
# tests/fixtures/<fw>/<case>/{raw.stdout,raw.stderr,artifacts/,
# fixture.toml,expected.json}; expected.json blessed separately
# via FASTTEST_BLESS=1 in the golden tests.
#
# Prerequisites: pytest 9.1.1 (system), node/npm for fixture-local
# vitest/jest installs, and a built binary (igl build). xdist case
# needs pytest-xdist: a venv is created at
# ${PLUGIN_XDIST_VENV:-/tmp/fasttest-plugin-venv} if missing.
set -euo pipefail

REPO="$(cd "$(dirname "$0")/../.." && pwd)"
FIX="$REPO/tests/fixtures"
SCRATCH=/tmp/fasttest-capture
DATE="$(date -u +%F)"
PYTEST_VER="$(pytest --version | head -1)"
FT="${FASTTEST_BIN:-}"
if [[ -z "$FT" ]]; then
  for cand in "$REPO/.igel/target/debug/fasttest" "$REPO/target/debug/fasttest"; do
    [[ -x "$cand" ]] && FT="$cand" && break
  done
fi
[[ -n "$FT" && -x "$FT" ]] || { echo "built fasttest binary not found (igl build first)"; exit 1; }

gp() { echo "$FIX/$1/$2"; }

write_toml() { # <dir> <fw> <case> <runner> <version> <command> <exit> <notes>
  local dir="$1"; mkdir -p "$dir/artifacts"
  cat > "$dir/fixture.toml" <<EOF
framework = "$2"
case = "$3"
runner = "$4"
runner_version = "$5"
command = "$6"
captured_at = "$DATE"
exit_kind = "$7"
invocation = "test"
doctests_present = false
EOF
  if [[ -n "${8:-}" ]]; then printf 'notes = "%s"\n' "$8" >> "$dir/fixture.toml"; fi
}

# copy_run <fw> <case> <projdir> <statedir> <artifact-names...>
copy_run() {
  local fw="$1" case="$2" statedir="$3"; shift 3
  local d; d="$(gp "$fw" "$case")"; mkdir -p "$d/artifacts"
  local run; run="$(ls -1d "$statedir"/runs/*/ | tail -1)"
  cp "$run/stdout" "$d/raw.stdout"; cp "$run/stderr" "$d/raw.stderr"
  for a in "$@"; do cp "$run/artifacts/$a" "$d/artifacts/$a"; done
  echo "$fw/$case captured from $run"
}

fresh() { rm -rf "$SCRATCH/$1"; mkdir -p "$SCRATCH/$1"; echo "$SCRATCH/$1"; }

run_ft() { # <projdir> <statedir> <args...>
  local proj="$1" state="$2"; shift 2
  (cd "$proj" && "$FT" run --state-dir "$state" "$@" > /dev/null 2>&1) || true
}

# ================================================================ pytest
PYFAIL="$(fresh plugin-pyfail)"
mkdir -p "$PYFAIL/tests"
cat > "$PYFAIL/tests/test_mixed.py" <<'EOF'
import pytest

def test_ok():
    assert 1 + 1 == 2

def test_bad():
    assert "a".upper() == "Z", "wrong letter"

def test_err():
    raise ValueError("boom-42")

@pytest.mark.skip(reason="later")
def test_skip():
    assert False

@pytest.mark.xfail(strict=True, reason="known")
def test_xfail():
    assert False

@pytest.mark.parametrize("n", [1, 2])
def test_param(n):
    assert n > 0
EOF
cat > "$PYFAIL/tests/test_class.py" <<'EOF'
class TestGroup:
    def test_in_class_ok(self):
        assert True
EOF

run_ft "$PYFAIL" "$SCRATCH/plugin-state-fail" --json --plugin --runner pytest
copy_run pytest plugin-fail "$SCRATCH/plugin-state-fail" junit.xml fasttest-plugin.jsonl
write_toml "$(gp pytest plugin-fail)" pytest plugin-fail pytest "$PYTEST_VER" \
  "fasttest run --plugin --runner pytest (pytest -o junit_family=xunit1 --junitxml=<run> -rfE, PYTEST_ADDOPTS=-p fasttest_reporter)" \
  "code:1" "P5 plugin JSONL (hello/collected/reprcrash) + JUnit both captured; parser must prefer JSONL"

PYPASS="$(fresh plugin-pypass)"
mkdir -p "$PYPASS/tests"
cat > "$PYPASS/tests/test_ok.py" <<'EOF'
import pytest

def test_one():
    assert 1 + 1 == 2

@pytest.mark.skip(reason="later")
def test_skip():
    assert False

@pytest.mark.parametrize("n", [1, 2])
def test_param(n):
    assert n > 0
EOF
run_ft "$PYPASS" "$SCRATCH/plugin-state-pass" --json --plugin --runner pytest
copy_run pytest plugin-pass "$SCRATCH/plugin-state-pass" junit.xml fasttest-plugin.jsonl
write_toml "$(gp pytest plugin-pass)" pytest plugin-pass pytest "$PYTEST_VER" \
  "fasttest run --plugin --runner pytest" \
  "code:0" "P5 plugin pass: binary exits 7 (plugin_loaded defeats V1)"

PYCOLL="$(fresh plugin-pycoll)"
cat > "$PYCOLL/test_broken.py" <<'EOF'
import nonexistent_module_xyz

def test_never():
    pass
EOF
cat > "$PYCOLL/test_ok.py" <<'EOF'
def test_ok():
    assert True
EOF
run_ft "$PYCOLL" "$SCRATCH/plugin-state-coll" --json --plugin --runner pytest
copy_run pytest plugin-collection "$SCRATCH/plugin-state-coll" junit.xml fasttest-plugin.jsonl
write_toml "$(gp pytest plugin-collection)" pytest plugin-collection pytest "$PYTEST_VER" \
  "fasttest run --plugin --runner pytest" \
  "code:2" "P5 plugin collection_error record (ImportError while importing test module)"

# Missing-hello fallback: same fail project, plugin variant that
# loads and runs but never writes a hello record -> JUnit path.
NOHELLO="$(fresh plugin-nohello)"
python3 - "$REPO/crates/fasttest/src/service/plugins/fasttest_reporter.py" "$NOHELLO/fasttest_reporter.py" <<'PY'
import sys
src = open(sys.argv[1]).read().replace('"type": "hello"', '"type": "xello"')
open(sys.argv[2], "w").write(src)
PY
run_ft "$PYFAIL" "$SCRATCH/plugin-state-nohello" --json --plugin="$NOHELLO" --runner pytest
copy_run pytest plugin-fallback "$SCRATCH/plugin-state-nohello" junit.xml fasttest-plugin.jsonl
write_toml "$(gp pytest plugin-fallback)" pytest plugin-fallback pytest "$PYTEST_VER" \
  "fasttest run --plugin=<no-hello variant dir> --runner pytest" \
  "code:1" "VAL-PLUGIN-001: hello missing -> JUnit fallback, totals/outcomes identical to plugin-fail"

# xdist: venv with pytest-xdist (created if absent).
VENV="${PLUGIN_XDIST_VENV:-/tmp/fasttest-plugin-venv}"
if [[ ! -x "$VENV/bin/pytest" ]]; then
  python3 -m venv "$VENV" && "$VENV/bin/pip" install -q pytest-xdist || VENV=""
fi
if [[ -n "$VENV" && -x "$VENV/bin/pytest" ]]; then
  XDIST_VER="$("$VENV/bin/python" -c 'import xdist; print(xdist.__version__)' 2>/dev/null || echo unknown)"
  (cd "$PYFAIL" && PATH="$VENV/bin:$PATH" "$FT" run --state-dir "$SCRATCH/plugin-state-xdist" --json --plugin --runner pytest -- -n 2 > /dev/null 2>&1) || true
  copy_run pytest plugin-xdist "$SCRATCH/plugin-state-xdist" junit.xml fasttest-plugin.jsonl
  write_toml "$(gp pytest plugin-xdist)" pytest plugin-xdist pytest "$PYTEST_VER + pytest-xdist $XDIST_VER (venv)" \
    "fasttest run --plugin --runner pytest -- -n 2" \
    "code:1" "VAL-PLUGIN-002: O_APPEND JSONL under xdist; totals must equal plugin-fail"
else
  echo "SKIP pytest/plugin-xdist (pytest-xdist unavailable)"
fi

# ================================================================ vitest
VPROJ="$(fresh plugin-vitest)"
cat > "$VPROJ/package.json" <<'EOF'
{"name":"fasttest-fixture-vitest-plugin","private":true,"type":"module",
 "devDependencies":{"vitest":"5.1.2"}}
EOF
mkdir -p "$VPROJ/tests"
cat > "$VPROJ/tests/math.test.js" <<'EOF'
import { describe, test, expect } from 'vitest';
describe('math', () => {
  test('adds', () => { expect(1 + 1).toBe(2); });
  test('fails', () => { expect(401).toBe(500); });
  test.skip('skipped one', () => { expect(false).toBe(true); });
});
EOF
cat > "$VPROJ/tests/pass.test.js" <<'EOF'
import { describe, test, expect } from 'vitest';
describe('math', () => {
  test('adds', () => { expect(1 + 1).toBe(2); });
  test('multiplies', () => { expect(2 * 3).toBe(6); });
});
EOF
(cd "$VPROJ" && npm install --no-audit --no-fund > /dev/null 2>&1)
VITEST_VER="$("$VPROJ/node_modules/.bin/vitest" --version 2>/dev/null | head -1)"

run_ft "$VPROJ" "$SCRATCH/plugin-state-vitest-fail" --json --plugin --runner vitest -- tests/math.test.js
copy_run vitest plugin-fail "$SCRATCH/plugin-state-vitest-fail" vitest.json fasttest-plugin.jsonl
write_toml "$(gp vitest plugin-fail)" vitest plugin-fail vitest "$VITEST_VER" \
  "fasttest run --plugin --runner vitest -- tests/math.test.js" \
  "code:1" "P5 vitest reporter JSONL alongside default+json (run-dir outputFile only)"

run_ft "$VPROJ" "$SCRATCH/plugin-state-vitest-pass" --json --plugin --runner vitest -- tests/pass.test.js
copy_run vitest plugin-pass "$SCRATCH/plugin-state-vitest-pass" vitest.json fasttest-plugin.jsonl
write_toml "$(gp vitest plugin-pass)" vitest plugin-pass vitest "$VITEST_VER" \
  "fasttest run --plugin --runner vitest -- tests/pass.test.js" \
  "code:0" "P5 vitest reporter pass: binary exits 7 (plugin_loaded defeats V1)"

# ================================================================ jest
JPROJ="$(fresh plugin-jest)"
cat > "$JPROJ/package.json" <<'EOF'
{"name":"fasttest-fixture-jest-plugin","private":true,
 "devDependencies":{"jest":"29.7.0"}}
EOF
cat > "$JPROJ/pass.test.js" <<'EOF'
describe('math', () => {
  test('adds', () => { expect(1 + 1).toBe(2); });
});
EOF
cat > "$JPROJ/fail.test.js" <<'EOF'
describe('math', () => {
  test('adds', () => { expect(1 + 1).toBe(2); });
  test('fails', () => { expect(401).toBe(500); });
});
EOF
(cd "$JPROJ" && npm install --no-audit --no-fund > /dev/null 2>&1)
JEST_VER="jest $("$JPROJ/node_modules/.bin/jest" --version 2>/dev/null | head -1)"

run_ft "$JPROJ" "$SCRATCH/plugin-state-jest-fail" --json --plugin --runner jest -- fail.test.js
copy_run jest plugin-fail "$SCRATCH/plugin-state-jest-fail" jest.json fasttest-plugin.jsonl
write_toml "$(gp jest plugin-fail)" jest plugin-fail jest "$JEST_VER" \
  "fasttest run --plugin --runner jest -- fail.test.js" \
  "code:1" "P5 jest reporter JSONL alongside default (--reporters=default --reporters=<plugin>)"

run_ft "$JPROJ" "$SCRATCH/plugin-state-jest-pass" --json --plugin --runner jest -- pass.test.js
copy_run jest plugin-pass "$SCRATCH/plugin-state-jest-pass" jest.json fasttest-plugin.jsonl
write_toml "$(gp jest plugin-pass)" jest plugin-pass jest "$JEST_VER" \
  "fasttest run --plugin --runner jest -- pass.test.js" \
  "code:0" "P5 jest reporter pass: binary exits 7 (plugin_loaded defeats V1)"

echo "done: plugin fixtures captured under $FIX/{pytest,vitest,jest}/plugin-*"
