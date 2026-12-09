#!/usr/bin/env bash
# Capture pytest/vitest/tsc/generic fixtures from REAL runners
# (ADR-021, TESTING.md). Companion to capture.sh (Rust runners):
# same layout (raw.stdout/raw.stderr/artifacts + fixture.toml),
# same rule — only */malformed/* cases are hand-written.
# JS installs are fixture-local (npm install inside the scratch
# copy only; never bare npx, never in the committed templates).
set -euo pipefail

REPO="$(cd "$(dirname "$0")/../.." && pwd)"
FIX="$REPO/tests/fixtures"
PROJ="$FIX/projects"
SCRATCH=/tmp/fasttest-capture
DATE="$(date -u +%F)"
PYTEST_VER="$(pytest --version | head -1)"
VITEST_VER=""   # filled after fixture-local install
TSC_VER=""      # filled after fixture-local install
PY_VER="$(python3 --version | head -1)"

gp() { echo "$FIX/$1/$2"; }

write_toml() { # <dir> <fw> <case> <runner> <version> <command> <exit> <invocation> <notes>
  local dir="$1"
  mkdir -p "$dir/artifacts"
  cat > "$dir/fixture.toml" <<EOF
framework = "$2"
case = "$3"
runner = "$4"
runner_version = "$5"
command = "$6"
captured_at = "$DATE"
exit_kind = "$7"
invocation = "$8"
doctests_present = false
EOF
  if [[ -n "${9:-}" ]]; then printf 'notes = "%s"\n' "$9" >> "$dir/fixture.toml"; fi
}

cap_with_exit() { # <casedir> <timeout-secs-or-0> -- <argv...>
  local dir="$1" tmo="$2"; shift 2; shift
  mkdir -p "$dir/artifacts"
  if [[ "$tmo" != "0" ]]; then
    python3 - "$tmo" "$dir" "$@" <<'PY'
import os, signal, subprocess, sys
tmo = float(sys.argv[1]); d = sys.argv[2]; argv = sys.argv[3:]
so = open(os.path.join(d, "raw.stdout"), "wb")
se = open(os.path.join(d, "raw.stderr"), "wb")
p = subprocess.Popen(argv, stdout=so, stderr=se, start_new_session=True)
try:
    rc = p.wait(timeout=tmo); kind = f"code:{rc}"
except subprocess.TimeoutExpired:
    os.killpg(p.pid, signal.SIGKILL); p.wait(); kind = "timed_out"
so.close(); se.close()
open(os.path.join(d, ".exit"), "w").write(kind)
PY
    EXIT_KIND_OVERRIDE="$(cat "$dir/.exit")"; rm -f "$dir/.exit"
    return
  fi
  local rc=0
  "$@" > "$dir/raw.stdout" 2> "$dir/raw.stderr" || rc=$?
  EXIT_KIND_OVERRIDE="code:$rc"
}

in_work() { local d="$1"; shift; pushd "$d" >/dev/null; "$@"; popd >/dev/null; }

fresh() { # fresh <template-name> <work-name>
  rm -rf "$SCRATCH/$2"; mkdir -p "$SCRATCH/$2"
  cp -r "$PROJ/$1/." "$SCRATCH/$2/"
  echo "$SCRATCH/$2"
}

mut() { python3 - "$1" "$2" <<'PY'
import sys
mode, path = sys.argv[1], sys.argv[2]
s = open(path).read()
if mode == "py-fail":
    s = s.replace('assert "a".upper() == "A"', 'assert "a".upper() == "Z", "wrong letter"', 1)
elif mode == "py-multi":
    s = s.replace("assert 1 + 1 == 2", 'assert 1 + 1 == 30, "first failure"', 1)
    s = s.replace('assert "a".upper() == "A"', 'assert "a".upper() == "Z", "second failure"', 1)
elif mode == "py-unicode":
    s += '''

def test_üricode_テスト():
    assert False, "unicode ident failure ✓"


def test_writes_non_utf8():
    import os
    os.write(1, b"raw \\xff\\xfe bytes\\n")
    assert False, "after non-utf8"
'''
elif mode == "py-param":
    s += '''

@pytest.mark.parametrize("x", [0, 1, 2, 3, 4, 5, 6, 7, "bad"])
def test_param_case(x):
    assert x != "bad"
'''
elif mode == "none":
    pass
else:
    raise SystemExit(f"unknown mut {mode}")
open(path, "w").write(s)
PY
}

mkdir -p "$SCRATCH"

# ---------------------------------------------------------------- pytest
PY="pytest -o junit_family=xunit1 --junitxml=<run>/junit.xml -rfE"
pytest_case() { # <case> <mode> <timeout> <target...>
  local case="$1" mode="$2" tmo="$3"; shift 3
  local dir; dir="$(gp pytest "$case")"
  local work; work="$(fresh python-single pywork)"
  mut "$mode" "$work/test_probe.py"
  rm -f "$dir/artifacts/junit.xml"
  if [[ $# -eq 0 ]]; then set -- .; fi
  in_work "$work" cap_with_exit "$dir" "$tmo" -- pytest -o junit_family=xunit1 \
    --junitxml="$SCRATCH/junit.xml" -rfE "$@"
  if [[ -f "$SCRATCH/junit.xml" ]]; then cp "$SCRATCH/junit.xml" "$dir/artifacts/junit.xml"; rm -f "$SCRATCH/junit.xml"; fi
  write_toml "$dir" pytest "$case" pytest "$PYTEST_VER" "$PY $*" "$EXIT_KIND_OVERRIDE" test
}

echo "== pytest cases ($PYTEST_VER)"
pytest_case pass none 0
pytest_case fail py-fail 0
pytest_case multi-fail-same-root py-multi 0
pytest_case parametrized py-param 0
pytest_case unicode py-unicode 0
# collection: bad-import module, run only that file
dir="$(gp pytest collection)"; work="$(fresh python-single pywork)"
printf 'import nonexistent_module_xyz\n\n\ndef test_x():\n    pass\n' > "$work/test_bad.py"
rm -f "$dir/artifacts/junit.xml"
in_work "$work" cap_with_exit "$dir" 0 -- pytest -o junit_family=xunit1 \
  --junitxml="$SCRATCH/junit.xml" -rfE test_bad.py
if [[ -f "$SCRATCH/junit.xml" ]]; then cp "$SCRATCH/junit.xml" "$dir/artifacts/junit.xml"; rm -f "$SCRATCH/junit.xml"; fi
write_toml "$dir" pytest collection pytest "$PYTEST_VER" "$PY test_bad.py" "$EXIT_KIND_OVERRIDE" test "import error during collection; JUnit testcase carries <error>"
# empty: existing dir with no tests -> exit 5
dir="$(gp pytest empty)"; work="$(fresh python-single pywork)"; mkdir -p "$work/emptydir"
rm -f "$dir/artifacts/junit.xml"
in_work "$work" cap_with_exit "$dir" 0 -- pytest -o junit_family=xunit1 \
  --junitxml="$SCRATCH/junit.xml" -rfE emptydir
if [[ -f "$SCRATCH/junit.xml" ]]; then cp "$SCRATCH/junit.xml" "$dir/artifacts/junit.xml"; rm -f "$SCRATCH/junit.xml"; fi
write_toml "$dir" pytest empty pytest "$PYTEST_VER" "$PY emptydir" "$EXIT_KIND_OVERRIDE" test "zero tests collected (exit 5)"
# timeout-partial: fast pass then sleep; SIGKILL after 3s (no JUnit)
dir="$(gp pytest timeout-partial)"; work="$(fresh python-single pywork)"
cat > "$work/test_slow.py" <<'EOF'
import time


def test_fast():
    assert True


def test_slow():
    time.sleep(60)
EOF
rm -f "$dir/artifacts/junit.xml"
in_work "$work" cap_with_exit "$dir" 3 -- pytest -o junit_family=xunit1 \
  --junitxml="$SCRATCH/junit.xml" -rfE test_slow.py
if [[ -f "$SCRATCH/junit.xml" ]]; then cp "$SCRATCH/junit.xml" "$dir/artifacts/junit.xml"; rm -f "$SCRATCH/junit.xml"; fi
write_toml "$dir" pytest timeout-partial pytest "$PYTEST_VER" "$PY test_slow.py (killed after 3s)" "$EXIT_KIND_OVERRIDE" test "killed mid-run: no JUnit written; text fallback supplies partials"
# huge: 1200 passing + 2 failing generated functions
dir="$(gp pytest huge)"; work="$(fresh python-single pywork)"
python3 - "$work/test_huge.py" <<'PY'
import sys
lines = []
for i in range(1200):
    lines.append(f"def test_huge_{i:04d}():\n    assert {i} == {i}\n")
lines.append('def test_huge_fail_a():\n    assert 1 == 2, "huge fail a"\n')
lines.append('def test_huge_fail_b():\n    assert 3 == 4, "huge fail b"\n')
open(sys.argv[1], "w").write("\n\n".join(lines))
PY
rm -f "$dir/artifacts/junit.xml"
in_work "$work" cap_with_exit "$dir" 0 -- pytest -o junit_family=xunit1 \
  --junitxml="$SCRATCH/junit.xml" -rfE test_huge.py
if [[ -f "$SCRATCH/junit.xml" ]]; then cp "$SCRATCH/junit.xml" "$dir/artifacts/junit.xml"; rm -f "$SCRATCH/junit.xml"; fi
write_toml "$dir" pytest huge pytest "$PYTEST_VER" "$PY test_huge.py" "$EXIT_KIND_OVERRIDE" test "1200 passing + 2 failing generated tests"

# ---------------------------------------------------------------- vitest
echo "== vitest cases (fixture-local npm install)"
jswork="$(fresh js-vitest jswork)"
in_work "$jswork" npm install --no-audit --no-fund >/dev/null
VITEST_VER="$("$jswork/node_modules/.bin/vitest" --version | head -1)"
VT="vitest run --reporter=default --reporter=json --outputFile=<run>/vitest.json"
echo "   $VITEST_VER"

vitest_case() { # <case> <timeout> <target...>
  local case="$1" tmo="$2"; shift 2
  local dir; dir="$(gp vitest "$case")"
  rm -f "$dir/artifacts/vitest.json"
  in_work "$jswork" cap_with_exit "$dir" "$tmo" -- ./node_modules/.bin/vitest run \
    --reporter=default --reporter=json --outputFile="$SCRATCH/vitest.json" "$@"
  if [[ -f "$SCRATCH/vitest.json" ]]; then cp "$SCRATCH/vitest.json" "$dir/artifacts/vitest.json"; rm -f "$SCRATCH/vitest.json"; fi
  write_toml "$dir" vitest "$case" vitest "$VITEST_VER" "$VT $*" "$EXIT_KIND_OVERRIDE" test
}

jmut() { python3 - "$1" "$2" <<'PY'
import sys
mode, path = sys.argv[1], sys.argv[2]
s = open(path).read()
if mode == "fail":
    s = s.replace("expect(1 + 1).toBe(2);", "expect(1 + 1).toBe(99);", 1)
elif mode == "multi":
    s = s.replace("expect(1 + 1).toBe(2);", "expect(1 + 1).toBe(30);", 1)
    s = s.replace("expect('a'.toUpperCase()).toBe('A');", "expect('a'.toUpperCase()).toBe('Z');", 1)
elif mode == "none":
    pass
else:
    raise SystemExit(f"unknown mut {mode}")
open(path, "w").write(s)
PY
}

MATH="$jswork/tests/math.test.ts"
reset_math() { cp "$PROJ/js-vitest/tests/math.test.ts" "$MATH"; }
# pass (unmutated template)
reset_math; vitest_case pass 0 tests/math.test.ts
reset_math; jmut fail "$MATH"; vitest_case fail 0 tests/math.test.ts
# multi-fail-same-root
reset_math
python3 - "$MATH" <<'PY'
import sys
p = sys.argv[1]; s = open(p).read()
s = s.replace("expect(1 + 1).toBe(2);", "expect(1 + 1).toBe(30);", 1)
s = s.replace("expect('a'.toUpperCase()).toBe('A');", "expect('a'.toUpperCase()).toBe('Z');", 1)
open(p, "w").write(s)
PY
vitest_case multi-fail-same-root 0 tests/math.test.ts
reset_math
# collection: broken import suite (empty assertionResults)
cat > "$jswork/tests/broken.test.ts" <<'EOF'
import { describe, it, expect } from 'vitest';
import { missing } from './does-not-exist';

describe('broken', () => {
  it('never runs', () => {
    expect(missing).toBeUndefined();
  });
});
EOF
vitest_case collection 0 tests/broken.test.ts
rm -f "$jswork/tests/broken.test.ts"
# timeout-partial: slow test, killed after 3s (no JSON written)
cat > "$jswork/tests/slow.test.ts" <<'EOF'
import { it, expect } from 'vitest';

it('fast case', () => {
  expect(true).toBe(true);
});

it('slow case', async () => {
  await new Promise((resolve) => setTimeout(resolve, 60000));
  expect(true).toBe(true);
});
EOF
vitest_case timeout-partial 3 tests/slow.test.ts
rm -f "$jswork/tests/slow.test.ts"
# empty: no test files under emptydir -> exit 1, zero tests in JSON
mkdir -p "$jswork/emptydir"
vitest_case empty 0 emptydir
# huge: 1200 passing + 2 failing generated its
python3 - "$jswork/tests/huge.test.ts" <<'PY'
import sys
lines = ["import { describe, it, expect } from 'vitest';", "", "describe('huge', () => {"]
for i in range(1200):
    lines.append(f"  it('huge case {i:04d}', () => {{ expect({i}).toBe({i}); }});")
lines.append("  it('huge fail a', () => { expect(1).toBe(2); });")
lines.append("  it('huge fail b', () => { expect(3).toBe(4); });")
lines.append("});")
open(sys.argv[1], "w").write("\n".join(lines) + "\n")
PY
vitest_case huge 0 tests/huge.test.ts
rm -f "$jswork/tests/huge.test.ts"
# parametrized: it.each with 8 passing rows + 1 failing row
cat > "$jswork/tests/param.test.ts" <<'EOF'
import { describe, it, expect } from 'vitest';

describe('param', () => {
  it.each([
    { label: 'zero', value: 0 },
    { label: 'one', value: 1 },
    { label: 'two', value: 2 },
    { label: 'three', value: 3 },
    { label: 'four', value: 4 },
    { label: 'five', value: 5 },
    { label: 'six', value: 6 },
    { label: 'seven', value: 7 },
    { label: 'bad', value: -1 },
  ])('case $label', ({ value }) => {
    expect(value).toBeGreaterThanOrEqual(0);
  });
});
EOF
vitest_case parametrized 0 tests/param.test.ts
rm -f "$jswork/tests/param.test.ts"
# unicode: unicode titles/messages + raw non-UTF-8 stdout write
cat > "$jswork/tests/unicode.test.ts" <<'EOF'
import { describe, it, expect } from 'vitest';

describe('ünicode suite ✓', () => {
  it('テスト passes', () => {
    expect('ü'.length).toBe(1);
  });

  it('writes non-utf8 then fails', () => {
    process.stdout.write(Buffer.from([0xff, 0xfe, 0x0a]));
    expect(1).toBe(2);
  });

  it('unicode message failure', () => {
    expect('héllo').toBe('wörld ✓');
  });
});
EOF
vitest_case unicode 0 tests/unicode.test.ts
rm -f "$jswork/tests/unicode.test.ts"

# ---------------------------------------------------------------- tsc
echo "== tsc cases (fixture-local npm install)"
tswork="$(fresh ts-single tswork)"
in_work "$tswork" npm install --no-audit --no-fund >/dev/null
TSC_VER="$("$tswork/node_modules/.bin/tsc" --version | head -1)"
TS="tsc --pretty false --noEmit -p tsconfig.json"
echo "   $TSC_VER"

tsc_case() { # <case> <timeout> <files-json>
  local case="$1" tmo="$2" files="$3"
  local dir; dir="$(gp tsc "$case")"
  python3 - "$tswork/tsconfig.json" "$files" <<'PY'
import json, sys
cfg = json.load(open(sys.argv[1])); cfg["files"] = json.loads(sys.argv[2])
json.dump(cfg, open(sys.argv[1], "w"), indent=2)
PY
  in_work "$tswork" cap_with_exit "$dir" "$tmo" -- ./node_modules/.bin/tsc --pretty false --noEmit -p tsconfig.json
  write_toml "$dir" tsc "$case" tsc "$TSC_VER" "$TS" "$EXIT_KIND_OVERRIDE" build
}

GOOD="$tswork/src/good.ts"
tsmut() { python3 - "$1" "$2" <<'PY'
import sys
mode, path = sys.argv[1], sys.argv[2]
s = open(path).read()
if mode == "fail":
    s = s.replace("export const n: number = 1;", 'export const n: number = "one";', 1)
elif mode == "multi":
    s = s.replace("export const n: number = 1;", 'export const n: number = "one";\nexport const m: string = 42;\nexport const k: boolean = "yes";', 1)
elif mode == "none":
    pass
else:
    raise SystemExit(f"unknown mut {mode}")
open(path, "w").write(s)
PY
}

reset_good() { cp "$PROJ/ts-single/src/good.ts" "$GOOD"; }
reset_good; tsc_case pass 0 '["src/good.ts"]'
reset_good; tsmut fail "$GOOD"; tsc_case fail 0 '["src/good.ts"]'
reset_good; tsmut multi "$GOOD"; tsc_case multi-fail-same-root 0 '["src/good.ts"]'
reset_good; tsc_case collection 0 '["src/missing.ts"]'
tsc_case empty 0 '[]'
# huge: 1200 type errors in one generated file
python3 - "$tswork/src/huge.ts" <<'PY'
import sys
lines = [f"export const v{i}: number = \"s{i}\";" for i in range(1200)]
open(sys.argv[1], "w").write("\n".join(lines) + "\n")
PY
tsc_case huge 0 '["src/huge.ts"]'
rm -f "$tswork/src/huge.ts"
# parametrized: 8 similar errors with distinct literals
python3 - "$tswork/src/params.ts" <<'PY'
import sys
vals = ['"alpha"', "42", "true", "null", '"beta"', "3.5", "[]", "{}"]
lines = [f"export const p{i}: number = {v};" for i, v in enumerate(vals)]
open(sys.argv[1], "w").write("\n".join(lines) + "\n")
PY
tsc_case parametrized 0 '["src/params.ts"]'
rm -f "$tswork/src/params.ts"
# unicode: unicode identifiers/types in error messages
cat > "$tswork/src/unicode.ts" <<'EOF'
export const über: number = "eins";
export type テスト型 = { 値: string };
export const w: テスト型 = { 値: 42 };
EOF
tsc_case unicode 0 '["src/unicode.ts"]'
rm -f "$tswork/src/unicode.ts"
# timeout-partial: very large generated program, killed after 3s
python3 - "$tswork/src/slow.ts" <<'PY'
import sys
lines = []
for i in range(500000):
    lines.append(f"export const s{i}: number = {i};")
open(sys.argv[1], "w").write("\n".join(lines) + "\n")
PY
tsc_case timeout-partial 3 '["src/slow.ts"]'
rm -f "$tswork/src/slow.ts"

# ---------------------------------------------------------------- generic (wrap)
echo "== generic cases (real sh/python3 commands via wrap)"
gen_case() { # <case> <timeout> <filename> ; script on stdin
  local case="$1" tmo="$2" file="$3"
  local dir; dir="$(gp generic "$case")"
  local work; work="$(fresh python-single genwork)"
  cat > "$work/$file"
  in_work "$work" cap_with_exit "$dir" "$tmo" -- python3 "$file"
  write_toml "$dir" generic "$case" python3 "$PY_VER" "python3 $file" "$EXIT_KIND_OVERRIDE" build "wrap heuristic capture (rm -rf scratch script)"
  rm -f "$work/$file"
}

gen_case pass 0 gen.py <<'EOF'
print("all good")
EOF
gen_case fail 0 gen.py <<'EOF'
import sys
print("src/main.py:12:5: error: boom happens")
sys.exit(1)
EOF
gen_case multi-fail-same-root 0 gen.py <<'EOF'
import sys
print("src/main.py:12:5: error: first boom")
print("src/main.py:40:9: error: second boom")
print("src/main.py:41:9: error: third boom")
sys.exit(1)
EOF
gen_case collection 0 gen.py <<'EOF'
import sys
print("ERROR collecting src/broken.py")
print("src/broken.py:1:1: error: import failed")
sys.exit(2)
EOF
gen_case empty 0 gen.py <<'EOF'
import sys
sys.exit(0)
EOF
gen_case parametrized 0 gen.py <<'EOF'
import sys
for i, v in enumerate([11, 22, 33, 44, 55, 66, 77, 99]):
    print(f"src/params.py:3:1: error: case {i} differs (value={v})")
sys.exit(1)
EOF
gen_case unicode 0 gen.py <<'EOF'
import os, sys
os.write(1, "src/ünicode.py:7:3: error: ünïcode failure ✓\n".encode("utf-8"))
os.write(1, b"raw \xff\xfe bytes\n")
sys.exit(1)
EOF
gen_case huge 0 gen.py <<'EOF'
import sys
for i in range(1200):
    print(f"src/gen.py:{i}:1: error: failure number {i}")
sys.exit(1)
EOF
gen_case timeout-partial 3 gen.py <<'EOF'
import sys, time
print("src/main.py:12:5: error: boom before hang", flush=True)
time.sleep(60)
EOF

# ---------------------------------------------------------------- malformed (hand-written only)
echo "== malformed cases (hand-written)"
malformed_common() { # <fw> <runner> <version> <command> <invocation> <notes>
  local dir; dir="$(gp "$1" malformed)"
  mkdir -p "$dir/artifacts"
  write_toml "$dir" "$1" malformed "$2" "$3" "$4" "code:1" "$5" "$6"
}

dir="$(gp pytest malformed)"; mkdir -p "$dir/artifacts"
cat > "$dir/artifacts/junit.xml" <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<testsuites name="pytest tests"><testsuite name="pytest" errors="0" failures="1" skipped="0" tests="2"><testcase classname="test_probe" name="test_passes_one" file="test_probe.py" line="3" time="0.000" /><testcase classname="test_probe" name="test_passes_two" file="test_probe.py" line="7" time="0.001"><failure message="AssertionError: wrong">def test_passes_two():
&gt;       assert False
E       AssertionError: wrong

test_probe.py:8: AssertionError</failure></testcase><test
EOF
cat > "$dir/raw.stdout" <<'EOF'
============================= test session starts ==============================
collected 2 items

test_probe.py .F
FAILED test_probe.py::test_passes_two - AssertionError: wrong
1 failed, 1 passed in 0.01s
EOF
: > "$dir/raw.stderr"
malformed_common pytest pytest "$PYTEST_VER" "pytest -o junit_family=xunit1 --junitxml=<run>/junit.xml -rfE (hand-written truncated)" test "hand-written truncated junit"

dir="$(gp vitest malformed)"; mkdir -p "$dir/artifacts"
cat > "$dir/artifacts/vitest.json" <<'EOF'
{"numTotalTests":2,"numPassedTests":1,"numFailedTests":1,"success":false,"testResults":[{"name":"/tmp/proj/tests/math.test.ts","status":"failed","message":"","assertionResults":[{"ancestorTitles":["math suite"],"fullName":"math suite adds numbers","title":"adds numbers","status":"passed","failureMessages":[]},{"ancestorTitles":["math suite"],"fullName":"math suite fails subtraction","title":"fails subtraction","status":"failed","failureMessages":["AssertionError: expected 1 to be 99"
EOF
cat > "$dir/raw.stdout" <<'EOF'

 RUN  v5.1.2 /tmp/proj

 ❯ tests/math.test.ts (2 tests | 1 failed)
   × math suite > fails subtraction
EOF
: > "$dir/raw.stderr"
malformed_common vitest vitest "$VITEST_VER" "vitest run --reporter=default --reporter=json --outputFile=<run>/vitest.json (hand-written truncated)" test "hand-written truncated JSON artifact"

dir="$(gp tsc malformed)"; mkdir -p "$dir/artifacts"
printf 'src/good.ts(1,7): error TS2322: Type '"'"'string'"'"' is not assignable to type '"'"'number'"'"'.\nsrc/good.ts(2,7): error TS2322: Type '"'"'number'"'"' is not assignable to type '"'"'str' > "$dir/raw.stdout"
: > "$dir/raw.stderr"
malformed_common tsc tsc "$TSC_VER" "tsc --pretty false --noEmit -p tsconfig.json (hand-written truncated)" build "hand-written truncated diagnostic line"

dir="$(gp generic malformed)"; mkdir -p "$dir/artifacts"
python3 - "$dir/raw.stdout" <<'PY'
import sys
data = b"\x1b[31msrc/main.py:12:5: error: boom\x1b[0m\n\xff\xfe garbage \x00\x01 not-a-diagnostic\nsrc/main.py:notanumber: error: broken location\n"
open(sys.argv[1], "wb").write(data)
PY
: > "$dir/raw.stderr"
malformed_common generic python3 "$PY_VER" "python3 gen.py (hand-written garbage bytes)" build "hand-written ANSI/binary garbage lines"

echo "captures written under $FIX/{pytest,vitest,tsc,generic}"
