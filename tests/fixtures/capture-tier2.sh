#!/usr/bin/env bash
# Capture Tier-2 adapter fixtures from REAL runners (ADR-021, TESTING.md).
# Companion to capture.sh / capture-pyjs.sh: same layout, same rule —
# only */malformed/* cases are hand-written. Scratch projects are built
# under /tmp/fasttest-capture/t2 (the golden normalizer folds that root),
# node_modules are symlinked from fixture-local installs (never committed,
# never bare npx in committed templates).
# Runners/versions expected on PATH (recorded verbatim in fixture.toml):
# go, node+jest@29, eslint@9, ruff, cargo-clippy, mvn (Java 21),
# gradle 9.1.0 dist, dotnet 8, @playwright/test 1.57.
set -uo pipefail

REPO="$(cd "$(dirname "$0")/../.." && pwd)"
FIX="$REPO/tests/fixtures"
SCRATCH=/tmp/fasttest-capture/t2
DATE="$(date -u +%F)"

export PATH="$HOME/.local/bin:$HOME/.dotnet:$PATH"
GRADLE_BIN="$(echo "$HOME"/.gradle/wrapper/dists/gradle-9.1.0-bin/*/gradle-9.1.0/bin/gradle)"
export PATH="$(dirname "$GRADLE_BIN"):$PATH"

GO_VER="$(go version | awk '{print $3" "$4}' | sed 's/^go //')"
NODE_VER="$(node --version)"
JEST_VER="jest $(node /tmp/fasttest-t2/js1/node_modules/jest/bin/jest.js --version 2>/dev/null || echo 29.7.0)"
ESLINT_VER="eslint $(node /tmp/fasttest-t2/js1/node_modules/eslint/bin/eslint.js --version 2>/dev/null || echo 9.39.5)"
RUFF_VER="$(ruff --version | awk '{print $2}' | sed 's/^/ruff /')"
CLIPPY_VER="$(cargo clippy --version 2>/dev/null | head -1)"
MVN_VER="$(mvn -v 2>/dev/null | head -1 | awk '{print $1" "$3}')"
GRADLE_VER="$("$GRADLE_BIN" --version 2>/dev/null | grep '^Gradle' | head -1)"
DOTNET_VER="$(dotnet --version 2>/dev/null)"
PW_VER="playwright $(node /tmp/fasttest-t2/pw1/node_modules/@playwright/test/cli.js --version 2>/dev/null | awk '{print $2}')"

gp() { echo "$FIX/$1/$2"; }

write_toml() { # <dir> <fw> <case> <runner> <version> <command> <exit> <invocation> [notes]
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

# cap_with_exit <casedir> <merged 0|1> <timeout-secs-or-0> -- <argv...>
cap_with_exit() {
  local dir="$1" merged="$2" tmo="$3"; shift 3; shift
  mkdir -p "$dir/artifacts"
  if [[ "$tmo" != "0" ]]; then
    python3 - "$tmo" "$dir" "$merged" "$@" <<'PY'
import os, signal, subprocess, sys
tmo = float(sys.argv[1]); d = sys.argv[2]; merged = sys.argv[3] == "1"; argv = sys.argv[4:]
so = open(os.path.join(d, "raw.stdout"), "wb")
se = so if merged else open(os.path.join(d, "raw.stderr"), "wb")
p = subprocess.Popen(argv, stdout=so, stderr=se, start_new_session=True)
try:
    rc = p.wait(timeout=tmo); kind = f"code:{rc}"
except subprocess.TimeoutExpired:
    os.killpg(p.pid, signal.SIGKILL); p.wait(); kind = "timed_out"
so.close()
if not merged: se.close()
open(os.path.join(d, ".exit"), "w").write(kind)
PY
    EXIT_KIND_OVERRIDE="$(cat "$dir/.exit")"
    if [[ "$merged" == "1" ]]; then : > "$dir/raw.stderr"; fi
    rm -f "$dir/.exit"
    return
  fi
  local rc=0
  if [[ "$merged" == "1" ]]; then
    "$@" > "$dir/raw.stdout" 2>&1 || rc=$?
    : > "$dir/raw.stderr"
  else
    "$@" > "$dir/raw.stdout" 2> "$dir/raw.stderr" || rc=$?
  fi
  EXIT_KIND_OVERRIDE="code:$rc"
}

in_work() { local d="$1"; shift; pushd "$d" >/dev/null; "$@"; popd >/dev/null; }
exit_kind() { echo "${EXIT_KIND_OVERRIDE:-code:0}"; }

rm -rf "$SCRATCH"; mkdir -p "$SCRATCH"
echo "== versions: go=$GO_VER jest=$JEST_VER eslint=$ESLINT_VER ruff=$RUFF_VER clippy=$CLIPPY_VER mvn=$MVN_VER gradle=$GRADLE_VER dotnet=$DOTNET_VER pw=$PW_VER node=$NODE_VER"

# ================================================================ go
GO_DIR="$SCRATCH/go"
mkdir -p "$GO_DIR"
printf 'module example.com/t2\n\ngo 1.23\n' > "$GO_DIR/go.mod"
GO_CMD="go test -json ./..."

go_case() { # <case> <timeout> -- writes a_test.go from stdin, runs, toml
  local case="$1" tmo="$2"; local d; d="$(gp go "$case")"
  cat > "$GO_DIR/a_test.go"
  in_work "$GO_DIR" cap_with_exit "$d" 0 "$tmo" -- go test -json ./...
  write_toml "$d" go "$case" go "go $GO_VER" "$GO_CMD" "$(exit_kind)" test
  echo "go/$case $(exit_kind) $(wc -c < "$d/raw.stdout")B"
}

go_case pass 0 <<'EOF'
package probe

import "testing"

func TestPassesOne(t *testing.T) {}
func TestPassesTwo(t *testing.T) {}
func TestSkipped(t *testing.T) { t.Skip("not today") }
EOF

go_case fail 0 <<'EOF'
package probe

import "testing"

func TestPasses(t *testing.T) {}
func TestFails(t *testing.T) { t.Fatal("expected 2 got 3") }
EOF

python3 - <<'PY'
lines = ['package probe\n\nimport "testing"\n']
for i in range(50):
    lines.append(f'func TestMultiSame{i:02d}(t *testing.T) {{ t.Fatal("expected 2 got 3") }}')
lines.append('func TestDistinct401(t *testing.T) { t.Fatal("status 401") }')
lines.append('func TestDistinct500(t *testing.T) { t.Fatal("status 500") }')
open('/tmp/fasttest-capture/t2/go-multi.txt','w').write('\n'.join(lines)+'\n')
PY
go_case multi-fail-same-root 0 < "$SCRATCH/go-multi.txt"

go_case collection 0 <<'EOF'
package probe

import "testing"

func TestBroken(t *testing.T) { thisSymbolDoesNotExist() }
EOF

go_case crash 0 <<'EOF'
package probe

import "testing"

func TestParent(t *testing.T) {
	t.Run("child_panic", func(t *testing.T) { panic("kaboom child") })
	t.Run("child_ok", func(t *testing.T) {})
}
EOF

go_case timeout-partial 6 <<'EOF'
package probe

import (
	"testing"
	"time"
)

func TestQuickOne(t *testing.T) {}
func TestQuickTwo(t *testing.T) {}
func TestSleeps(t *testing.T) { time.Sleep(60 * time.Second) }
EOF

python3 - <<'PY'
lines = ['package probe\n\nimport "testing"\n']
for i in range(1200):
    lines.append(f'func TestHuge{i:04d}(t *testing.T) {{}}')
lines.append('func TestHugeFailA(t *testing.T) { t.Fatal("huge fail a") }')
lines.append('func TestHugeFailB(t *testing.T) { t.Fatal("huge fail b") }')
open('/tmp/fasttest-capture/t2/go-huge.txt','w').write('\n'.join(lines)+'\n')
PY
d="$(gp go huge)"; mkdir -p "$d/artifacts"; cp "$SCRATCH/go-huge.txt" "$GO_DIR/a_test.go"
in_work "$GO_DIR" cap_with_exit "$d" 0 0 -- go test -json ./...
write_toml "$d" go huge go "go $GO_VER" "$GO_CMD" "$(exit_kind)" test
echo "go/huge $(exit_kind) $(wc -c < "$d/raw.stdout")B"

go_case parametrized 0 <<'EOF'
package probe

import "testing"

func TestTable(t *testing.T) {
	cases := []struct{ name string; in, want int }{
		{"one", 1, 1}, {"two", 2, 2}, {"three", 3, 3}, {"four", 4, 4},
		{"five", 5, 5}, {"six", 6, 66}, {"seven", 7, 7}, {"eight", 8, 8},
		{"nine", 9, 9}, {"ten", 10, 10},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			if c.in != c.want {
				t.Fatalf("in=%d want=%d", c.in, c.want)
			}
		})
	}
}
EOF

go_case unicode 0 <<'EOF'
package probe

import "testing"

func TestÜnïcodéPässes(t *testing.T) {}
func TestÜnïcodéFäïls(t *testing.T) { t.Fatal("échec 💥 unexpected ünïcodé") }
EOF

# go empty: module with no test files
mkdir -p "$SCRATCH/goempty"
printf 'module example.com/empty\n\ngo 1.23\n' > "$SCRATCH/goempty/go.mod"
printf 'package empty\n' > "$SCRATCH/goempty/doc.go"
d="$(gp go empty)"; mkdir -p "$d/artifacts"
in_work "$SCRATCH/goempty" cap_with_exit "$d" 0 0 -- go test -json ./...
write_toml "$d" go empty go "go $GO_VER" "$GO_CMD" "$(exit_kind)" test
echo "go/empty $(exit_kind)"

# go malformed (hand-written)
d="$(gp go malformed)"; mkdir -p "$d/artifacts"
cat > "$d/raw.stdout" <<'EOF'
{"Time":"2026-12-10T00:00:00Z","Action":"run","Package":"example.com/t2","Test":"TestTruncated"}
{"Time":"2026-12-10T00:00:01Z","Action":"pass","Package":"example.com/t2","Test":"TestTruncated","Elapsed":0.01}
{"Action":"output","Package":"example.com/t2","Test":"TestTruncated","Output":"trailing garbage {not json
EOF
: > "$d/raw.stderr"
write_toml "$d" go malformed go "go $GO_VER" "$GO_CMD" "code:1" test "hand-written: truncated test2json line"

# ================================================================ jest
JS_SRC=/tmp/fasttest-t2/js1
JS_DIR="$SCRATCH/js"; mkdir -p "$JS_DIR"
ln -sfn "$JS_SRC/node_modules" "$JS_DIR/node_modules"
printf '{ "name": "t2", "private": true }\n' > "$JS_DIR/package.json"
JEST_BIN="$JS_DIR/node_modules/.bin/jest"
JEST_CMD="jest --json --outputFile=<case>/artifacts/jest.json"

jest_case() { # <case> <timeout> [extra args...] -- spec on stdin
  local case="$1" tmo="$2"; shift 2; local d; d="$(gp jest "$case")"
  cat > "$JS_DIR/probe.test.js"
  rm -f "$JS_DIR/jest-out.json"
  in_work "$JS_DIR" cap_with_exit "$d" 0 "$tmo" -- "$JEST_BIN" --json --outputFile="$JS_DIR/jest-out.json" "$@"
  [[ -f "$JS_DIR/jest-out.json" ]] && cp "$JS_DIR/jest-out.json" "$d/artifacts/jest.json"
  write_toml "$d" jest "$case" jest "$JEST_VER" "$JEST_CMD" "$(exit_kind)" test
  echo "jest/$case $(exit_kind) art=$(test -f "$d/artifacts/jest.json" && echo yes || echo no)"
}

d="$(gp jest pass)"; mkdir -p "$d/artifacts"
cat > "$JS_DIR/probe.test.js" <<'EOF'
test('adds', () => { expect(1 + 1).toBe(2); });
test.skip('later', () => { expect(1).toBe(2); });
EOF
rm -f "$JS_DIR/jest-out.json"
in_work "$JS_DIR" cap_with_exit "$d" 0 0 -- "$JEST_BIN" --json --outputFile="$JS_DIR/jest-out.json"
cp "$JS_DIR/jest-out.json" "$d/artifacts/jest.json"
write_toml "$d" jest pass jest "$JEST_VER" "$JEST_CMD" "$(exit_kind)" test
echo "jest/pass $(exit_kind)"

jest_case fail 0 <<'EOF'
describe('math', () => {
  test('adds', () => { expect(1 + 1).toBe(2); });
  test('fails 401', () => { expect(401).toBe(200); });
});
EOF

python3 - <<'PY'
lines = ["describe('bulk', () => {"]
for i in range(50):
    lines.append(f"  test('same{i:02d}', () => {{ expect(2).toBe(3); }});")
lines.append("  test('distinct', () => { expect('a').toBe('b'); });")
lines.append("});")
open('/tmp/fasttest-capture/t2/jest-multi.txt','w').write('\n'.join(lines)+'\n')
PY
d="$(gp jest multi-fail-same-root)"; mkdir -p "$d/artifacts"; cp "$SCRATCH/jest-multi.txt" "$JS_DIR/probe.test.js"; rm -f "$JS_DIR/jest-out.json"
in_work "$JS_DIR" cap_with_exit "$d" 0 0 -- "$JEST_BIN" --json --outputFile="$JS_DIR/jest-out.json"
cp "$JS_DIR/jest-out.json" "$d/artifacts/jest.json"
write_toml "$d" jest multi-fail-same-root jest "$JEST_VER" "$JEST_CMD" "$(exit_kind)" test
echo "jest/multi-fail-same-root $(exit_kind)"

jest_case collection 0 <<'EOF'
require('./does-not-exist-module');
test('never runs', () => { expect(1).toBe(1); });
EOF

# timeout-partial: first suite finishes (stderr), second suite
# sync-hangs so jest's own testTimeout cannot fire; the kill at
# 10s leaves partial stderr and no JSON artifact.
printf "test('quick a', () => { expect(1).toBe(1); });\n" > "$JS_DIR/a.test.js"
printf "test('hangs', () => { while (true) {} });\n" > "$JS_DIR/b.test.js"
rm -f "$JS_DIR/probe.test.js" "$JS_DIR/jest-out.json"
d="$(gp jest timeout-partial)"; mkdir -p "$d/artifacts"; rm -f "$d/artifacts/jest.json"
in_work "$JS_DIR" cap_with_exit "$d" 0 10 -- "$JEST_BIN" --json --outputFile="$JS_DIR/jest-out.json" a.test.js b.test.js
[[ -f "$JS_DIR/jest-out.json" ]] && cp "$JS_DIR/jest-out.json" "$d/artifacts/jest.json"
write_toml "$d" jest timeout-partial jest "$JEST_VER" "$JEST_CMD" "$(exit_kind)" test
echo "jest/timeout-partial $(exit_kind)"
rm -f "$JS_DIR/a.test.js" "$JS_DIR/b.test.js"

python3 - <<'PY'
lines = []
for i in range(1200):
    lines.append(f"test('huge{i:04d}', () => {{ expect({i}).toBe({i}); }});")
lines.append("test('huge fail a', () => { expect(1).toBe(2); });")
lines.append("test('huge fail b', () => { expect(1).toBe(2); });")
open('/tmp/fasttest-capture/t2/jest-huge.txt','w').write('\n'.join(lines)+'\n')
PY
d="$(gp jest huge)"; mkdir -p "$d/artifacts"; cp "$SCRATCH/jest-huge.txt" "$JS_DIR/probe.test.js"; rm -f "$JS_DIR/jest-out.json"
in_work "$JS_DIR" cap_with_exit "$d" 0 0 -- "$JEST_BIN" --json --outputFile="$JS_DIR/jest-out.json"
cp "$JS_DIR/jest-out.json" "$d/artifacts/jest.json"
write_toml "$d" jest huge jest "$JEST_VER" "$JEST_CMD" "$(exit_kind)" test
echo "jest/huge $(exit_kind)"

jest_case parametrized 0 <<'EOF'
test.each([
  [1, 1, 2],
  [2, 2, 4],
  [3, 3, 7],
  [4, 4, 8],
])('add %i+%i=%i', (a, b, want) => { expect(a + b).toBe(want); });
EOF

jest_case unicode 0 <<'EOF'
test('ünïcodé ✓ passes', () => { expect('💥').toBe('💥'); });
test('échec ünïcodé ✗ fails', () => { expect('café').toBe('thé ☕'); });
EOF

# jest empty: pattern matches nothing
d="$(gp jest empty)"; mkdir -p "$d/artifacts"
printf "test('x', () => { expect(1).toBe(1); });\n" > "$JS_DIR/probe.test.js"
rm -f "$JS_DIR/jest-out.json"
in_work "$JS_DIR" cap_with_exit "$d" 0 0 -- "$JEST_BIN" --json --outputFile="$JS_DIR/jest-out.json" no-such-test-file-zzz
[[ -f "$JS_DIR/jest-out.json" ]] && cp "$JS_DIR/jest-out.json" "$d/artifacts/jest.json"
write_toml "$d" jest empty jest "$JEST_VER" "$JEST_CMD" "$(exit_kind)" test
echo "jest/empty $(exit_kind)"

# jest malformed (hand-written)
d="$(gp jest malformed)"; mkdir -p "$d/artifacts"
printf 'not json at all {{{' > "$d/artifacts/jest.json"
printf '{"numTotalTests":1,"testResults":[{"assertionResults":[{"title":"x"' > "$d/raw.stdout"
: > "$d/raw.stderr"
write_toml "$d" jest malformed jest "$JEST_VER" "$JEST_CMD" "code:1" test "hand-written: truncated JSON artifact and stdout"

# ================================================================ eslint
ESL_DIR="$SCRATCH/eslint"; mkdir -p "$ESL_DIR"
ln -sfn "$JS_SRC/node_modules" "$ESL_DIR/node_modules"
cat > "$ESL_DIR/eslint.config.mjs" <<'EOF'
export default [
  { rules: {
    "no-unused-vars": "error",
    "eqeqeq": "error",
    "no-console": "warn",
  } },
];
EOF
ESL_BIN="$ESL_DIR/node_modules/.bin/eslint"
ESL_CMD="eslint -f json <files>"

eslint_case() { # <case> <timeout> <files...>
  local case="$1" tmo="$2"; shift 2; local d; d="$(gp eslint "$case")"
  in_work "$ESL_DIR" cap_with_exit "$d" 0 "$tmo" -- "$ESL_BIN" -f json "$@"
  write_toml "$d" eslint "$case" eslint "$ESLINT_VER" "$ESL_CMD" "$(exit_kind)" lint
  echo "eslint/$case $(exit_kind) $(wc -c < "$d/raw.stdout")B"
}

printf 'const x = 1;\nmodule.exports = x;\n' > "$ESL_DIR/clean.js"
printf 'const unusedA = 1;\nif (1 == 1) { console.log("hi"); }\n' > "$ESL_DIR/bad.js"
eslint_case pass 0 clean.js
eslint_case fail 0 bad.js

python3 - <<'PY'
lines = []
for i in range(50):
    lines.append(f'const sameUnused{i} = {i};')
lines.append('if ("a" == "a") { console.log("distinct"); }')
open('/tmp/fasttest-capture/t2/eslint-multi.txt','w').write('\n'.join(lines)+'\n')
PY
cp "$SCRATCH/eslint-multi.txt" "$ESL_DIR/multi.js"
eslint_case multi-fail-same-root 0 multi.js

printf 'const broken = ;\n' > "$ESL_DIR/broken.js"
eslint_case collection 0 broken.js

mkdir -p "$ESL_DIR/many"
python3 - <<'PY'
import os
base='/tmp/fasttest-capture/t2/eslint/many'
for i in range(300):
    open(f'{base}/f{i:03d}.js','w').write('const z = 1;\nmodule.exports = z;\n')
PY
eslint_case timeout-partial 0.15 many/
# (eslint prints only at the end, so a kill leaves empty stdout + timed_out)

: > "$ESL_DIR/empty.js"
eslint_case empty 0 empty.js

python3 - <<'PY'
lines = []
for i in range(1200):
    lines.append(f'const hugeUnused{i} = {i};')
lines.append('module.exports = 1;')
open('/tmp/fasttest-capture/t2/eslint-huge.txt','w').write('\n'.join(lines)+'\n')
PY
cp "$SCRATCH/eslint-huge.txt" "$ESL_DIR/huge.js"
eslint_case huge 0 huge.js

mkdir -p "$ESL_DIR/perfile"; rm -f "$ESL_DIR/perfile"/*.js
python3 - <<'PY'
base='/tmp/fasttest-capture/t2/eslint/perfile'
for i in range(120):
    open(f'{base}/p{i:03d}.js','w').write(f'const unused{i} = {i};\n')
PY
eslint_case parametrized 0 perfile/

printf 'const café = "☕";\nconst ünïcodéUnused = 1; // 💥 comment\nmodule.exports = café;\n' > "$ESL_DIR/unicode.js"
eslint_case unicode 0 unicode.js

# eslint malformed (hand-written)
d="$(gp eslint malformed)"; mkdir -p "$d/artifacts"
printf '[{"filePath":"/x.js","messages":[{"ruleId":"no-unused-vars","severity":2,"message":"x is defined but never used.","line":1,"column":1}],"errorCount":1' > "$d/raw.stdout"
: > "$d/raw.stderr"
write_toml "$d" eslint malformed eslint "$ESLINT_VER" "$ESL_CMD" "code:1" lint "hand-written: truncated JSON array"

# ================================================================ ruff
RUFF_DIR="$SCRATCH/ruff"; mkdir -p "$RUFF_DIR"
RUFF_CMD="ruff check --output-format=json <files>"

ruff_case() { # <case> <timeout> <files...>
  local case="$1" tmo="$2"; shift 2; local d; d="$(gp ruff "$case")"
  in_work "$RUFF_DIR" cap_with_exit "$d" 0 "$tmo" -- ruff check --output-format=json "$@"
  write_toml "$d" ruff "$case" ruff "$RUFF_VER" "$RUFF_CMD" "$(exit_kind)" lint
  echo "ruff/$case $(exit_kind) $(wc -c < "$d/raw.stdout")B"
}

printf 'x = 1\nprint(x)\n' > "$RUFF_DIR/clean.py"
printf 'import os\n\n\ndef f():\n    return "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"\n' > "$RUFF_DIR/bad.py"
ruff_case pass 0 clean.py
ruff_case fail 0 bad.py

python3 - <<'PY'
lines = ['import os  # F401 distinct']
for i in range(50):
    lines.append(f'def same{i:02d}():')
    lines.append(f'    unused_value = {i}  # F841 same-root x50')
    lines.append('    return 1')
open('/tmp/fasttest-capture/t2/ruff-multi.txt','w').write('\n'.join(lines)+'\n')
PY
cp "$SCRATCH/ruff-multi.txt" "$RUFF_DIR/multi.py"
ruff_case multi-fail-same-root 0 multi.py

printf 'def broken(:\n    pass\n' > "$RUFF_DIR/broken.py"
ruff_case collection 0 broken.py

mkdir -p "$RUFF_DIR/many2"
python3 - <<'PY'
base='/tmp/fasttest-capture/t2/ruff/many2'
for i in range(4000):
    open(f'{base}/g{i:04d}.py','w').write('import os\n\nx = 1\nprint(x)\n')
PY
# ruff prints only at the end; a kill mid-scan leaves empty
# stdout + timed_out (window is machine-dependent).
ruff_case timeout-partial 0.03 many2/

: > "$RUFF_DIR/empty.py"
ruff_case empty 0 empty.py

python3 - <<'PY'
lines = []
for i in range(1200):
    lines.append(f'def huge{i:04d}():')
    lines.append(f'    unused_value = {i}')
    lines.append('    return 1')
open('/tmp/fasttest-capture/t2/ruff-huge.txt','w').write('\n'.join(lines)+'\n')
PY
cp "$SCRATCH/ruff-huge.txt" "$RUFF_DIR/huge.py"
ruff_case huge 0 huge.py

mkdir -p "$RUFF_DIR/perfile"; rm -f "$RUFF_DIR/perfile"/*.py
python3 - <<'PY'
base='/tmp/fasttest-capture/t2/ruff/perfile'
for i in range(120):
    open(f'{base}/p{i:03d}.py','w').write(f'import os  # unused{i}\nbadName{i} = {i}\n')
PY
ruff_case parametrized 0 perfile/

printf '# café 💥 ünïcodé\nBadVariable = 1\nimport os\n' > "$RUFF_DIR/unicode.py"
ruff_case unicode 0 unicode.py

d="$(gp ruff malformed)"; mkdir -p "$d/artifacts"
printf '[{"code":"F401","filename":"/x.py","message":"os imported but unused","location":{"row":1,"column":8},"end_location":{"row":1,"colu' > "$d/raw.stdout"
: > "$d/raw.stderr"
write_toml "$d" ruff malformed ruff "$RUFF_VER" "$RUFF_CMD" "code:1" lint "hand-written: truncated JSON array"

# ================================================================ clippy
CLIP_DIR="$SCRATCH/clippy"; mkdir -p "$CLIP_DIR/src"
printf '[package]\nname = "clip1"\nversion = "0.1.0"\nedition = "2021"\n' > "$CLIP_DIR/Cargo.toml"
CLIP_CMD="cargo clippy --message-format=json"

clippy_case() { # <case> <timeout> [extra cargo args...] -- lib.rs on stdin
  local case="$1" tmo="$2"; shift 2; local d; d="$(gp clippy "$case")"
  cat > "$CLIP_DIR/src/lib.rs"
  rm -rf "$CLIP_DIR/target"
  in_work "$CLIP_DIR" cap_with_exit "$d" 1 "$tmo" -- cargo clippy --message-format=json "$@"
  write_toml "$d" clippy "$case" clippy "$CLIPPY_VER" "$CLIP_CMD" "$(exit_kind)" lint
  echo "clippy/$case $(exit_kind) $(wc -c < "$d/raw.stdout")B"
}

clippy_case pass 0 <<'EOF'
pub fn add(a: i32, b: i32) -> i32 {
    a + b
}
EOF

clippy_case fail 0 -- -D warnings <<'EOF'
pub fn f() -> i32 {
    let x = 1;
    x
}
EOF

python3 - <<'PY'
lines = []
for i in range(50):
    lines.append(f'pub fn multi{i:02d}() -> i32 {{ let y = {i}; y }}')
lines.append('pub fn distinct() -> bool { let b = true; b }')
open('/tmp/fasttest-capture/t2/clippy-multi.txt','w').write('\n'.join(lines)+'\n')
PY
d="$(gp clippy multi-fail-same-root)"; mkdir -p "$d/artifacts"
cp "$SCRATCH/clippy-multi.txt" "$CLIP_DIR/src/lib.rs"; rm -rf "$CLIP_DIR/target"
in_work "$CLIP_DIR" cap_with_exit "$d" 1 0 -- cargo clippy --message-format=json -- -D warnings
write_toml "$d" clippy multi-fail-same-root clippy "$CLIPPY_VER" "$CLIP_CMD" "$(exit_kind)" lint
echo "clippy/multi $(exit_kind)"

clippy_case collection 0 <<'EOF'
pub fn broken() -> i32 {
    undefined_symbol_here
}
EOF

python3 - <<'PY'
lines = [f'pub fn huge{i:04d}() -> i32 {{ let y = {i}; y }}' for i in range(1200)]
open('/tmp/fasttest-capture/t2/clippy-timeout.txt','w').write('\n'.join(lines)+'\n')
PY
d="$(gp clippy timeout-partial)"; mkdir -p "$d/artifacts"
cp "$SCRATCH/clippy-timeout.txt" "$CLIP_DIR/src/lib.rs"; rm -rf "$CLIP_DIR/target"
# tight kill window (machine-dependent): partial JSON lines survive
in_work "$CLIP_DIR" cap_with_exit "$d" 1 0.15 -- cargo clippy --message-format=json
write_toml "$d" clippy timeout-partial clippy "$CLIPPY_VER" "$CLIP_CMD" "$(exit_kind)" lint
echo "clippy/timeout-partial $(exit_kind)"

clippy_case empty 0 <<'EOF'
// intentionally empty library surface
EOF

python3 - <<'PY'
lines = []
for i in range(1200):
    lines.append(f'pub fn huge{i:04d}() -> i32 {{ let y = {i}; y }}')
open('/tmp/fasttest-capture/t2/clippy-huge.txt','w').write('\n'.join(lines)+'\n')
PY
d="$(gp clippy huge)"; mkdir -p "$d/artifacts"; cp "$SCRATCH/clippy-huge.txt" "$CLIP_DIR/src/lib.rs"; rm -rf "$CLIP_DIR/target"
in_work "$CLIP_DIR" cap_with_exit "$d" 1 0 -- cargo clippy --message-format=json -- -D warnings
write_toml "$d" clippy huge clippy "$CLIPPY_VER" "$CLIP_CMD" "$(exit_kind)" lint
echo "clippy/huge $(exit_kind) $(wc -c < "$d/raw.stdout")B"

mkdir -p "$CLIP_DIR/src/modules"; rm -f "$CLIP_DIR/src/modules"/*.rs
python3 - <<'PY'
base='/tmp/fasttest-capture/t2/clippy/src'
mods = []
for i in range(60):
    mods.append(f'pub mod m{i:02d};')
    open(f'{base}/m{i:02d}.rs','w').write(f'pub fn param{i:02d}() -> i32 {{ let y = {i}; y }}\n')
open(base+'/lib.rs','w').write('\n'.join(mods)+'\n')
PY
d="$(gp clippy parametrized)"; mkdir -p "$d/artifacts"; rm -rf "$CLIP_DIR/target"
in_work "$CLIP_DIR" cap_with_exit "$d" 1 0 -- cargo clippy --message-format=json -- -D warnings
write_toml "$d" clippy parametrized clippy "$CLIPPY_VER" "$CLIP_CMD" "$(exit_kind)" lint
echo "clippy/parametrized $(exit_kind)"

clippy_case unicode 0 -- -D warnings <<'EOF'
pub fn über() -> i32 {
    let café = 1;
    café
}
EOF

d="$(gp clippy malformed)"; mkdir -p "$d/artifacts"
printf '{not json at all\n{"reason":"compiler-message","message":{"rendered":"warning: x' > "$d/raw.stdout"
: > "$d/raw.stderr"
write_toml "$d" clippy malformed clippy "$CLIPPY_VER" "$CLIP_CMD" "code:101" lint "hand-written: truncated cargo JSON lines"

# ================================================================ maven
MVN_DIR="$SCRATCH/mvn"; mkdir -p "$MVN_DIR/src/test/java/com/example"
cat > "$MVN_DIR/pom.xml" <<'EOF'
<project xmlns="http://maven.apache.org/POM/4.0.0">
  <modelVersion>4.0.0</modelVersion>
  <groupId>com.example</groupId>
  <artifactId>probe</artifactId>
  <version>1.0</version>
  <properties>
    <project.build.sourceEncoding>UTF-8</project.build.sourceEncoding>
    <maven.compiler.release>21</maven.compiler.release>
    <junit.version>5.11.3</junit.version>
  </properties>
  <dependencies>
    <dependency>
      <groupId>org.junit.jupiter</groupId>
      <artifactId>junit-jupiter</artifactId>
      <version>${junit.version}</version>
      <scope>test</scope>
    </dependency>
  </dependencies>
  <build>
    <plugins>
      <plugin>
        <groupId>org.apache.maven.plugins</groupId>
        <artifactId>maven-compiler-plugin</artifactId>
        <version>3.13.0</version>
      </plugin>
      <plugin>
        <groupId>org.apache.maven.plugins</groupId>
        <artifactId>maven-surefire-plugin</artifactId>
        <version>3.5.2</version>
      </plugin>
    </plugins>
  </build>
</project>
EOF
MVN_CMD="mvn --batch-mode test"

mvn_case() { # <case> <timeout> -- CalcTest.java on stdin (or NONE for empty)
  local case="$1" tmo="$2"; local d; d="$(gp maven "$case")"
  if [[ "$1" == "empty" ]]; then rm -f "$MVN_DIR/src/test/java/com/example/"*.java; else cat > "$MVN_DIR/src/test/java/com/example/CalcTest.java"; fi
  rm -rf "$MVN_DIR/target"
  in_work "$MVN_DIR" cap_with_exit "$d" 0 "$tmo" -- mvn --batch-mode test
  mkdir -p "$d/artifacts"; cp "$MVN_DIR"/target/surefire-reports/TEST-*.xml "$d/artifacts/" 2>/dev/null || true
  write_toml "$d" maven "$case" maven "$MVN_VER" "$MVN_CMD" "$(exit_kind)" test
  echo "maven/$case $(exit_kind) art=$(ls "$d/artifacts" 2>/dev/null | wc -l)"
}

mvn_case pass 0 <<'EOF'
package com.example;
import org.junit.jupiter.api.Test;
import static org.junit.jupiter.api.Assertions.*;
class CalcTest {
    @Test void passesOne() { assertEquals(2, 1 + 1); }
    @Test void passesTwo() { assertEquals(4, 2 + 2); }
    @org.junit.jupiter.api.Disabled void skippedOne() { fail("no"); }
}
EOF

mvn_case fail 0 <<'EOF'
package com.example;
import org.junit.jupiter.api.Test;
import static org.junit.jupiter.api.Assertions.*;
class CalcTest {
    @Test void passes() { assertEquals(2, 1 + 1); }
    @Test void fails401() { assertEquals(200, 401, "status"); }
}
EOF

python3 - <<'PY'
lines = ['package com.example;',
'import org.junit.jupiter.api.Test;',
'import static org.junit.jupiter.api.Assertions.*;',
'class CalcTest {']
for i in range(50):
    lines.append(f'    @Test void same{i:02d}() {{ assertEquals(2, 3); }}')
lines.append('    @Test void distinct401() { assertEquals(401, 500); }')
lines.append('}')
open('/tmp/fasttest-capture/t2/mvn-multi.txt','w').write('\n'.join(lines)+'\n')
PY
d="$(gp maven multi-fail-same-root)"; mkdir -p "$d/artifacts"
cp "$SCRATCH/mvn-multi.txt" "$MVN_DIR/src/test/java/com/example/CalcTest.java"; rm -rf "$MVN_DIR/target"
in_work "$MVN_DIR" cap_with_exit "$d" 0 0 -- mvn --batch-mode test
cp "$MVN_DIR"/target/surefire-reports/TEST-*.xml "$d/artifacts/" 2>/dev/null || true
write_toml "$d" maven multi-fail-same-root maven "$MVN_VER" "$MVN_CMD" "$(exit_kind)" test
echo "maven/multi $(exit_kind)"

mvn_case collection 0 <<'EOF'
package com.example;
import org.junit.jupiter.api.Test;
class CalcTest {
    @Test void broken() { thisSymbolDoesNotExist(); }
}
EOF

mvn_case timeout-partial 25 <<'EOF'
package com.example;
import org.junit.jupiter.api.Test;
import static org.junit.jupiter.api.Assertions.*;
class CalcTest {
    @Test void quick() { assertEquals(2, 1 + 1); }
    @Test void sleeps() throws Exception { Thread.sleep(120_000); }
}
EOF

mvn_case empty 0 < /dev/null

python3 - <<'PY'
lines = ['package com.example;',
'import org.junit.jupiter.api.Test;',
'import static org.junit.jupiter.api.Assertions.*;',
'class CalcTest {']
for i in range(1200):
    lines.append(f'    @Test void huge{i:04d}() {{ assertEquals({i}, {i}); }}')
lines.append('    @Test void hugeFailA() { assertEquals(1, 2); }')
lines.append('    @Test void hugeFailB() { assertEquals(1, 2); }')
lines.append('}')
open('/tmp/fasttest-capture/t2/mvn-huge.txt','w').write('\n'.join(lines)+'\n')
PY
d="$(gp maven huge)"; mkdir -p "$d/artifacts"
cp "$SCRATCH/mvn-huge.txt" "$MVN_DIR/src/test/java/com/example/CalcTest.java"; rm -rf "$MVN_DIR/target"
in_work "$MVN_DIR" cap_with_exit "$d" 0 0 -- mvn --batch-mode test
cp "$MVN_DIR"/target/surefire-reports/TEST-*.xml "$d/artifacts/" 2>/dev/null || true
write_toml "$d" maven huge maven "$MVN_VER" "$MVN_CMD" "$(exit_kind)" test
echo "maven/huge $(exit_kind) $(wc -c < "$d"/artifacts/*.xml 2>/dev/null | tail -1)"

mvn_case parametrized 0 <<'EOF'
package com.example;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.CsvSource;
import static org.junit.jupiter.api.Assertions.assertEquals;
class CalcTest {
    @ParameterizedTest
    @CsvSource({"1, 1, 2", "2, 2, 4", "3, 3, 7", "4, 4, 8", "5, 5, 10", "6, 6, 13"})
    void addsParam(int a, int b, int want) { assertEquals(want, a + b); }
}
EOF

mvn_case unicode 0 <<'EOF'
package com.example;
import org.junit.jupiter.api.Test;
import static org.junit.jupiter.api.Assertions.*;
class CalcTest {
    @Test void ünïcodéPässes() { assertEquals("café", "café"); }
    @Test void ünïcodéFäïls() { assertEquals("thé 💥", "café", "échec ünïcodé"); }
}
EOF

d="$(gp maven malformed)"; mkdir -p "$d/artifacts"
cat > "$d/artifacts/TEST-com.example.CalcTest.xml" <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<testsuite name="com.example.CalcTest" tests="3" failures="1">
  <testcase name="passes" classname="com.example.CalcTest"/>
  <testcase name="fails" classname="com.example.CalcTest"><failure message="expected 2 got 3"
EOF
printf '[INFO] BUILD FAILURE\n' > "$d/raw.stdout"
: > "$d/raw.stderr"
write_toml "$d" maven malformed maven "$MVN_VER" "$MVN_CMD" "code:1" test "hand-written: truncated surefire XML"

# ================================================================ gradle
GR_DIR="$SCRATCH/gradle"; mkdir -p "$GR_DIR/src/test/java/com/example"
cat > "$GR_DIR/build.gradle" <<'EOF'
plugins { id 'java' }
repositories { mavenCentral() }
dependencies {
    testImplementation platform('org.junit:junit-bom:5.11.3')
    testImplementation 'org.junit.jupiter:junit-jupiter'
    testRuntimeOnly 'org.junit.platform:junit-platform-launcher'
}
test { useJUnitPlatform() }
EOF
GR_CMD="gradle --console=plain test"

gradle_case() { # <case> <timeout> -- CalcTest.java on stdin (empty = NONE arg via file /dev/null)
  local case="$1" tmo="$2"; local d; d="$(gp gradle "$case")"
  if [[ "$1" == "empty" ]]; then rm -f "$GR_DIR/src/test/java/com/example/"*.java; else cat > "$GR_DIR/src/test/java/com/example/CalcTest.java"; fi
  rm -rf "$GR_DIR/build" "$GR_DIR/.gradle"
  in_work "$GR_DIR" cap_with_exit "$d" 0 "$tmo" -- gradle --console=plain test
  mkdir -p "$d/artifacts"; cp "$GR_DIR"/build/test-results/test/TEST-*.xml "$d/artifacts/" 2>/dev/null || true
  write_toml "$d" gradle "$case" gradle "$GRADLE_VER" "$GR_CMD" "$(exit_kind)" test
  echo "gradle/$case $(exit_kind) art=$(ls "$d/artifacts" 2>/dev/null | wc -l)"
}

gradle_case pass 0 <<'EOF'
package com.example;
import org.junit.jupiter.api.Test;
import static org.junit.jupiter.api.Assertions.*;
class CalcTest {
    @Test void passesOne() { assertEquals(2, 1 + 1); }
    @Test void passesTwo() { assertEquals(4, 2 + 2); }
    @org.junit.jupiter.api.Disabled void skippedOne() { fail("no"); }
}
EOF

gradle_case fail 0 <<'EOF'
package com.example;
import org.junit.jupiter.api.Test;
import static org.junit.jupiter.api.Assertions.*;
class CalcTest {
    @Test void passes() { assertEquals(2, 1 + 1); }
    @Test void fails401() { assertEquals(200, 401, "status"); }
}
EOF

python3 - <<'PY'
lines = ['package com.example;',
'import org.junit.jupiter.api.Test;',
'import static org.junit.jupiter.api.Assertions.*;',
'class CalcTest {']
for i in range(50):
    lines.append(f'    @Test void same{i:02d}() {{ assertEquals(2, 3); }}')
lines.append('    @Test void distinct401() { assertEquals(401, 500); }')
lines.append('}')
open('/tmp/fasttest-capture/t2/gradle-multi.txt','w').write('\n'.join(lines)+'\n')
PY
d="$(gp gradle multi-fail-same-root)"; mkdir -p "$d/artifacts"
cp "$SCRATCH/gradle-multi.txt" "$GR_DIR/src/test/java/com/example/CalcTest.java"; rm -rf "$GR_DIR/build" "$GR_DIR/.gradle"
in_work "$GR_DIR" cap_with_exit "$d" 0 0 -- gradle --console=plain test
cp "$GR_DIR"/build/test-results/test/TEST-*.xml "$d/artifacts/" 2>/dev/null || true
write_toml "$d" gradle multi-fail-same-root gradle "$GRADLE_VER" "$GR_CMD" "$(exit_kind)" test
echo "gradle/multi $(exit_kind)"

gradle_case collection 0 <<'EOF'
package com.example;
import org.junit.jupiter.api.Test;
class CalcTest {
    @Test void broken() { thisSymbolDoesNotExist(); }
}
EOF

gradle_case timeout-partial 30 <<'EOF'
package com.example;
import org.junit.jupiter.api.Test;
import static org.junit.jupiter.api.Assertions.*;
class CalcTest {
    @Test void quick() { assertEquals(2, 1 + 1); }
    @Test void sleeps() throws Exception { Thread.sleep(120_000); }
}
EOF

gradle_case empty 0 < /dev/null

python3 - <<'PY'
lines = ['package com.example;',
'import org.junit.jupiter.api.Test;',
'import static org.junit.jupiter.api.Assertions.*;',
'class CalcTest {']
for i in range(1200):
    lines.append(f'    @Test void huge{i:04d}() {{ assertEquals({i}, {i}); }}')
lines.append('    @Test void hugeFailA() { assertEquals(1, 2); }')
lines.append('    @Test void hugeFailB() { assertEquals(1, 2); }')
lines.append('}')
open('/tmp/fasttest-capture/t2/gradle-huge.txt','w').write('\n'.join(lines)+'\n')
PY
d="$(gp gradle huge)"; mkdir -p "$d/artifacts"
cp "$SCRATCH/gradle-huge.txt" "$GR_DIR/src/test/java/com/example/CalcTest.java"; rm -rf "$GR_DIR/build" "$GR_DIR/.gradle"
in_work "$GR_DIR" cap_with_exit "$d" 0 0 -- gradle --console=plain test
cp "$GR_DIR"/build/test-results/test/TEST-*.xml "$d/artifacts/" 2>/dev/null || true
write_toml "$d" gradle huge gradle "$GRADLE_VER" "$GR_CMD" "$(exit_kind)" test
echo "gradle/huge $(exit_kind)"

gradle_case parametrized 0 <<'EOF'
package com.example;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.CsvSource;
import static org.junit.jupiter.api.Assertions.assertEquals;
class CalcTest {
    @ParameterizedTest
    @CsvSource({"1, 1, 2", "2, 2, 4", "3, 3, 7", "4, 4, 8", "5, 5, 10", "6, 6, 13"})
    void addsParam(int a, int b, int want) { assertEquals(want, a + b); }
}
EOF

gradle_case unicode 0 <<'EOF'
package com.example;
import org.junit.jupiter.api.Test;
import static org.junit.jupiter.api.Assertions.*;
class CalcTest {
    @Test void ünïcodéPässes() { assertEquals("café", "café"); }
    @Test void ünïcodéFäïls() { assertEquals("thé 💥", "café", "échec ünïcodé"); }
}
EOF

d="$(gp gradle malformed)"; mkdir -p "$d/artifacts"
cat > "$d/artifacts/TEST-com.example.CalcTest.xml" <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<testsuite name="com.example.CalcTest" tests="3" skipped="0" failures="1" errors="0">
  <testcase name="passes()" classname="com.example.CalcTest"/>
  <testcase name="fails()" classname="com.example.CalcTest"><failure message="expected 2 got 3" type="org.opentest4j.AssertionFailedError"
EOF
printf 'BUILD FAILED\n' > "$d/raw.stdout"
: > "$d/raw.stderr"
write_toml "$d" gradle malformed gradle "$GRADLE_VER" "$GR_CMD" "code:1" test "hand-written: truncated test-results XML"

# ================================================================ dotnet
DN_DIR="$SCRATCH/dotnet"; mkdir -p "$DN_DIR"
cp -r /tmp/fasttest-t2/dotnet1/*.csproj "$DN_DIR/" 2>/dev/null || cat > "$DN_DIR/Probe.csproj" <<'EOF'
<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup>
    <TargetFramework>net8.0</TargetFramework>
    <ImplicitUsings>enable</ImplicitUsings>
    <Nullable>enable</Nullable>
  </PropertyGroup>
  <ItemGroup>
    <PackageReference Include="Microsoft.NET.Test.Sdk" Version="17.11.0" />
    <PackageReference Include="xunit" Version="2.9.2" />
    <PackageReference Include="xunit.runner.visualstudio" Version="2.8.2" />
  </ItemGroup>
</Project>
EOF
DN_CMD="dotnet test --logger trx;LogFileName=<case>/artifacts/results.trx"

dotnet_case() { # <case> <timeout> -- UnitTest1.cs on stdin (empty handled by caller)
  local case="$1" tmo="$2"; local d; d="$(gp dotnet "$case")"
  cat > "$DN_DIR/UnitTest1.cs"
  rm -rf "$DN_DIR/TestResults" "$DN_DIR/bin" "$DN_DIR/obj"
  in_work "$DN_DIR" cap_with_exit "$d" 0 "$tmo" -- dotnet test --logger "trx;LogFileName=$d/artifacts/results.trx"
  write_toml "$d" dotnet "$case" dotnet "$DOTNET_VER" "$DN_CMD" "$(exit_kind)" test
  echo "dotnet/$case $(exit_kind) art=$(test -s "$d/artifacts/results.trx" && echo yes || echo no)"
}

dotnet_case pass 0 <<'EOF'
using Xunit;
public class CalcTests
{
    [Fact] public void PassesOne() { Assert.Equal(2, 1 + 1); }
    [Fact] public void PassesTwo() { Assert.Equal(4, 2 + 2); }
    [Fact(Skip = "not today")] public void SkippedOne() { Assert.Equal(1, 2); }
}
EOF

dotnet_case fail 0 <<'EOF'
using Xunit;
public class CalcTests
{
    [Fact] public void Passes() { Assert.Equal(2, 1 + 1); }
    [Fact] public void Fails401() { Assert.Equal(200, 401); }
}
EOF

python3 - <<'PY'
lines = ['using Xunit;', 'public class CalcTests', '{']
for i in range(50):
    lines.append(f'    [Fact] public void Same{i:02d}() {{ Assert.Equal(2, 3); }}')
lines.append('    [Fact] public void Distinct401() { Assert.Equal(401, 500); }')
lines.append('}')
open('/tmp/fasttest-capture/t2/dotnet-multi.txt','w').write('\n'.join(lines)+'\n')
PY
d="$(gp dotnet multi-fail-same-root)"; mkdir -p "$d/artifacts"
cp "$SCRATCH/dotnet-multi.txt" "$DN_DIR/UnitTest1.cs"; rm -rf "$DN_DIR/TestResults" "$DN_DIR/bin" "$DN_DIR/obj"
in_work "$DN_DIR" cap_with_exit "$d" 0 0 -- dotnet test --logger "trx;LogFileName=$d/artifacts/results.trx"
write_toml "$d" dotnet multi-fail-same-root dotnet "$DOTNET_VER" "$DN_CMD" "$(exit_kind)" test
echo "dotnet/multi $(exit_kind)"

dotnet_case collection 0 <<'EOF'
using Xunit;
public class CalcTests
{
    [Fact] public void Broken() { ThisSymbolDoesNotExist(); }
}
EOF

dotnet_case timeout-partial 25 <<'EOF'
using System.Threading;
using Xunit;
public class CalcTests
{
    [Fact] public void Quick() { Assert.Equal(2, 1 + 1); }
    [Fact] public void Sleeps() { Thread.Sleep(120_000); }
}
EOF

d="$(gp dotnet empty)"; mkdir -p "$d/artifacts"
cat > "$DN_DIR/UnitTest1.cs" <<'EOF'
using Xunit;
public class CalcTests
{
    public void NotATest() { Assert.Equal(2, 1 + 1); }
}
EOF
rm -rf "$DN_DIR/TestResults" "$DN_DIR/bin" "$DN_DIR/obj"
in_work "$DN_DIR" cap_with_exit "$d" 0 0 -- dotnet test --logger "trx;LogFileName=$d/artifacts/results.trx"
write_toml "$d" dotnet empty dotnet "$DOTNET_VER" "$DN_CMD" "$(exit_kind)" test
echo "dotnet/empty $(exit_kind) art=$(test -s "$d/artifacts/results.trx" && echo yes || echo no)"

python3 - <<'PY'
lines = ['using Xunit;', 'public class CalcTests', '{']
for i in range(1200):
    lines.append(f'    [Fact] public void Huge{i:04d}() {{ Assert.Equal({i}, {i}); }}')
lines.append('    [Fact] public void HugeFailA() { Assert.Equal(1, 2); }')
lines.append('    [Fact] public void HugeFailB() { Assert.Equal(1, 2); }')
lines.append('}')
open('/tmp/fasttest-capture/t2/dotnet-huge.txt','w').write('\n'.join(lines)+'\n')
PY
d="$(gp dotnet huge)"; mkdir -p "$d/artifacts"
cp "$SCRATCH/dotnet-huge.txt" "$DN_DIR/UnitTest1.cs"; rm -rf "$DN_DIR/TestResults" "$DN_DIR/bin" "$DN_DIR/obj"
in_work "$DN_DIR" cap_with_exit "$d" 0 0 -- dotnet test --logger "trx;LogFileName=$d/artifacts/results.trx"
write_toml "$d" dotnet huge dotnet "$DOTNET_VER" "$DN_CMD" "$(exit_kind)" test
echo "dotnet/huge $(exit_kind)"

dotnet_case parametrized 0 <<'EOF'
using Xunit;
public class CalcTests
{
    [Theory]
    [InlineData(1, 1, 2)]
    [InlineData(2, 2, 4)]
    [InlineData(3, 3, 7)]
    [InlineData(4, 4, 8)]
    [InlineData(5, 5, 10)]
    [InlineData(6, 6, 13)]
    public void Adds(int a, int b, int want) { Assert.Equal(want, a + b); }
}
EOF

dotnet_case unicode 0 <<'EOF'
using Xunit;
public class CalcTests
{
    [Fact] public void ÜnïcodéPässes() { Assert.Equal("café", "café"); }
    [Fact] public void ÜnïcodéFäïls() { Assert.Equal("thé 💥", "café"); }
}
EOF

d="$(gp dotnet malformed)"; mkdir -p "$d/artifacts"
printf '\xef\xbb\xbf<?xml version="1.0"?><TestRun><Results><UnitTestResult testName="Passes" outcome="Passed" duration="00:00:00.001"/><UnitTestResult testName="Fails' > "$d/artifacts/results.trx"
printf 'Failed!  - Failed:     1, Passed:     1\n' > "$d/raw.stdout"
: > "$d/raw.stderr"
write_toml "$d" dotnet malformed dotnet "$DOTNET_VER" "$DN_CMD" "code:1" test "hand-written: TRX truncated mid-result"

# ================================================================ playwright
PW_SRC=/tmp/fasttest-t2/pw1
PW_DIR="$SCRATCH/pw"; mkdir -p "$PW_DIR"
ln -sfn "$PW_SRC/node_modules" "$PW_DIR/node_modules"
printf '{ "name": "t2", "private": true }\n' > "$PW_DIR/package.json"
PW_BIN="$PW_DIR/node_modules/.bin/playwright"
PW_CMD="playwright test --reporter=junit (PLAYWRIGHT_JUNIT_OUTPUT_NAME=<case>/artifacts/playwright.xml)"

pw_case() { # <case> <timeout> -- spec on stdin
  local case="$1" tmo="$2"; local d; d="$(gp playwright "$case")"
  mkdir -p "$d/artifacts"
  cat > "$PW_DIR/probe.spec.js"
  rm -rf "$PW_DIR/test-results"
  PLAYWRIGHT_JUNIT_OUTPUT_NAME="$d/artifacts/playwright.xml" \
    in_work "$PW_DIR" cap_with_exit "$d" 0 "$tmo" -- "$PW_BIN" test --reporter=junit
  write_toml "$d" playwright "$case" playwright "$PW_VER" "$PW_CMD" "$(exit_kind)" test
  echo "playwright/$case $(exit_kind) art=$(test -s "$d/artifacts/playwright.xml" && echo yes || echo no)"
}

pw_case pass 0 <<'EOF'
const { test, expect } = require('@playwright/test');
test('passes one', async () => { expect(1 + 1).toBe(2); });
test('passes two', async () => { expect(2 + 2).toBe(4); });
test.skip('skipped one', async () => { expect(1).toBe(2); });
EOF

pw_case fail 0 <<'EOF'
const { test, expect } = require('@playwright/test');
test('passes', async () => { expect(1 + 1).toBe(2); });
test('fails 401', async () => { expect(401).toBe(200); });
EOF

python3 - <<'PY'
lines = ["const { test, expect } = require('@playwright/test');"]
for i in range(50):
    lines.append(f"test('same{i:02d}', async () => {{ expect(2).toBe(3); }});")
lines.append("test('distinct401', async () => { expect(401).toBe(500); });")
open('/tmp/fasttest-capture/t2/pw-multi.txt','w').write('\n'.join(lines)+'\n')
PY
d="$(gp playwright multi-fail-same-root)"; mkdir -p "$d/artifacts"
cp "$SCRATCH/pw-multi.txt" "$PW_DIR/probe.spec.js"; rm -rf "$PW_DIR/test-results"
PLAYWRIGHT_JUNIT_OUTPUT_NAME="$d/artifacts/playwright.xml" in_work "$PW_DIR" cap_with_exit "$d" 0 0 -- "$PW_BIN" test --reporter=junit
write_toml "$d" playwright multi-fail-same-root playwright "$PW_VER" "$PW_CMD" "$(exit_kind)" test
echo "playwright/multi $(exit_kind)"

pw_case collection 0 <<'EOF'
throw new Error('spec exploded at import');
const { test } = require('@playwright/test');
test('never runs', async () => {});
EOF

pw_case timeout-partial 20 <<'EOF'
const { test, expect } = require('@playwright/test');
test('quick', async () => { expect(1).toBe(1); });
test('hangs', async () => { await new Promise(() => {}); });
EOF

python3 - <<'PY'
lines = ["const { test, expect } = require('@playwright/test');"]
for i in range(400):
    lines.append(f"test('huge{i:04d}', async () => {{ expect({i}).toBe({i}); }});")
lines.append("test('huge fail a', async () => { expect(1).toBe(2); });")
lines.append("test('huge fail b', async () => { expect(1).toBe(2); });")
open('/tmp/fasttest-capture/t2/pw-huge.txt','w').write('\n'.join(lines)+'\n')
PY
d="$(gp playwright huge)"; mkdir -p "$d/artifacts"
cp "$SCRATCH/pw-huge.txt" "$PW_DIR/probe.spec.js"; rm -rf "$PW_DIR/test-results"
PLAYWRIGHT_JUNIT_OUTPUT_NAME="$d/artifacts/playwright.xml" in_work "$PW_DIR" cap_with_exit "$d" 0 0 -- "$PW_BIN" test --reporter=junit
write_toml "$d" playwright huge playwright "$PW_VER" "$PW_CMD" "$(exit_kind)" test
echo "playwright/huge $(exit_kind)"

pw_case parametrized 0 <<'EOF'
const { test, expect } = require('@playwright/test');
for (const [a, b, want] of [[1, 1, 2], [2, 2, 4], [3, 3, 7], [4, 4, 8], [5, 5, 10], [6, 6, 13]]) {
  test(`add ${a}+${b}=${want}`, async () => { expect(a + b).toBe(want); });
}
EOF

pw_case unicode 0 <<'EOF'
const { test, expect } = require('@playwright/test');
test('ünïcodé ✓ passes', async () => { expect('café').toBe('café'); });
test('échec ünïcodé ✗ fails', async () => { expect('thé 💥').toBe('café'); });
EOF

d="$(gp playwright empty)"; mkdir -p "$d/artifacts"; rm -f "$PW_DIR"/*.spec.js; rm -rf "$PW_DIR/test-results"
PLAYWRIGHT_JUNIT_OUTPUT_NAME="$d/artifacts/playwright.xml" in_work "$PW_DIR" cap_with_exit "$d" 0 0 -- "$PW_BIN" test --reporter=junit
write_toml "$d" playwright empty playwright "$PW_VER" "$PW_CMD" "$(exit_kind)" test
echo "playwright/empty $(exit_kind) art=$(test -s "$d/artifacts/playwright.xml" && echo yes || echo no)"

d="$(gp playwright malformed)"; mkdir -p "$d/artifacts"
cat > "$d/artifacts/playwright.xml" <<'EOF'
<?xml version="1.0"?>
<testsuites><testsuite name="probe.spec.js" tests="2" failures="1">
<testcase name="passes" classname="probe.spec.js"/>
<testcase name="fails 401" classname="probe.spec.js"><failure><![CDATA[expect(received).toBe(expected)
EOF
printf '  1 failed\n' > "$d/raw.stdout"
: > "$d/raw.stderr"
write_toml "$d" playwright malformed playwright "$PW_VER" "$PW_CMD" "code:1" test "hand-written: truncated JUnit XML"

echo "== done; scratch kept at $SCRATCH"
