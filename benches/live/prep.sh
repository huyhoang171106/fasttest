#!/usr/bin/env bash
# Prepare M4 snapshots under /tmp/fasttest-wild (disk; /dev/shm is reserved). Setup only: runs serially under
# nice/ionice so it never competes with timed runs. Idempotent per repo.
set -euo pipefail
export TMPDIR=/tmp GOCACHE=/tmp/fasttest-wild/gocache GOTMPDIR=/tmp/fasttest-wild/gotmp GOPATH=/tmp/gopath NPM_CONFIG_CACHE=/tmp/npm-cache UV_CACHE_DIR=/tmp/uv-cache
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_BUILD_JOBS=2 GOMAXPROCS=2 GOFLAGS=-trimpath  # trimpath: go cache hits across trial dirs
W=/tmp/fasttest-wild; SNAP=$W/snapshots; VENV=$W/venvs
HERE="$(cd "$(dirname "$0")" && pwd)"
LOW=(nice -n 10 ionice -c3)
mkdir -p "$SNAP" "$VENV" "$W/gocache" "$W/gotmp" /tmp/ab-competitors
install -m 755 "$HERE/headroom-test" /tmp/ab-competitors/headroom-test

clone() { # name url
  [[ -d $SNAP/$1/.git ]] || "${LOW[@]}" git clone -q --depth 1 "$2" "$SNAP/$1"
  echo "$1 $(git -C "$SNAP/$1" rev-parse HEAD)"
}

step="${1:-all}"
if [[ $step == all || $step == bat ]]; then
  clone bat https://github.com/sharkdp/bat
  # cargo, not igl: agents run plain `cargo test`; target must match that layout.
  (cd "$SNAP/bat" && CARGO_TARGET_DIR="$SNAP/bat/target" "${LOW[@]}" cargo test --no-run -q)
fi
if [[ $step == all || $step == hugo ]]; then
  clone hugo https://github.com/gohugoio/hugo
  (cd "$SNAP/hugo" && "${LOW[@]}" go mod download && "${LOW[@]}" go test -v ./common/paths/ ./helpers/ >/dev/null)
fi
if [[ $step == all || $step == httpx ]]; then
  clone httpx https://github.com/encode/httpx
  [[ -x $VENV/httpx/bin/python ]] || uv venv -q -p 3.12 "$VENV/httpx"
  (cd "$SNAP/httpx" && "${LOW[@]}" uv pip install -q -p "$VENV/httpx/bin/python" -r requirements.txt \
     && uv pip uninstall -q -p "$VENV/httpx/bin/python" httpx || true)
fi
if [[ $step == all || $step == click ]]; then
  [[ -d $SNAP/click/.git ]] || "${LOW[@]}" git clone -q --depth 1 --branch 8.1.8 https://github.com/pallets/click "$SNAP/click"
  [[ -x $VENV/click/bin/python ]] || uv venv -q -p 3.12 "$VENV/click"
  "${LOW[@]}" uv pip install -q -p "$VENV/click/bin/python" "pytest<9"
  # src layout without installing click: tests import the trial dir's src/.
  echo "import os, sys; sys.path.insert(0, os.path.join(os.getcwd(), 'src'))" \
    > "$("$VENV/click/bin/python" -c 'import site; print(site.getsitepackages()[0])')/trialsrc.pth"
fi
if [[ $step == all || $step == immer ]]; then
  clone immer https://github.com/immerjs/immer
  (cd "$SNAP/immer" && "${LOW[@]}" npx -y yarn@1 install --frozen-lockfile --ignore-scripts --silent)
fi
