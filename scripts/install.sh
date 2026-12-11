#!/usr/bin/env bash
# Install fasttest and automatically integrate MCP + instructions with all
# coding agents installed on this machine (idempotent, supports --uninstall / --dry-run).
set -euo pipefail

REPO_SLUG="huyhoang171106/fasttest"
BIN_DIR="${FASTTEST_BIN_DIR:-$HOME/.local/bin}"
DRY_RUN=0
UNINSTALL=0
WITH_MCP=1
WITH_INSTRUCTIONS=1
SKIP_BUILD=0

usage() {
  cat <<'EOF'
Usage: scripts/install.sh [options]

Options:
  --bin-dir <dir>       Install binary into <dir> (default: ~/.local/bin)
  --skip-build          Use existing binary on PATH or in target/release without building
  --no-mcp              Skip MCP server registration
  --no-instructions     Skip agent instructions snippet integration
  --uninstall           Remove fasttest MCP entries and instruction blocks (keeps binary unless removed manually)
  --dry-run             Print what would change without writing files
  -h, --help            Show this help
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --bin-dir)
      BIN_DIR="$2"
      shift 2
      ;;
    --skip-build)
      SKIP_BUILD=1
      shift
      ;;
    --no-mcp)
      WITH_MCP=0
      shift
      ;;
    --no-instructions)
      WITH_INSTRUCTIONS=0
      shift
      ;;
    --uninstall)
      UNINSTALL=1
      shift
      ;;
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

SCRIPT_DIR=""
if [[ -n "${BASH_SOURCE[0]:-}" && -f "${BASH_SOURCE[0]}" ]]; then
  SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
fi
REPO_ROOT=""
if [[ -n "$SCRIPT_DIR" && -f "$SCRIPT_DIR/../Cargo.toml" ]]; then
  REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
fi

DEFAULT_SNIPPET='## Tests: use fasttest
- Run tests as `fasttest <your usual command>`: `fasttest cargo test`, `fasttest pytest`, `fasttest go test ./...`, `fasttest npx vitest run`, or `fasttest .venv/bin/python -m pytest`. `fasttest run` auto-detects.
- If `fasttest run` reports a missing module/runner (e.g. wrong Python), pass your working runner to `fasttest` (`fasttest /path/to/python -m pytest`) rather than dropping `fasttest`.
- Output is already bounded (`<=4 KB`); do not pipe through `head`/`tail` or also run the raw test command.
- Read `<site file:line>` first (the bug is usually in the source it calls). Use `fasttest detail <ref>` or `fasttest raw last --stream stdout` only if needed.
- Exit 0 = passed. 1 = test failures. 7 = passed but unverified (not a crash, not a failure).
- Keep the scope you were given: after a fix, rerun the same command (or `fasttest rerun` for only the failed tests, then that command). Do not widen to `fasttest run` unless the task asks for the whole suite.'

if [[ -n "$REPO_ROOT" && -f "$REPO_ROOT/docs/integrations/AGENTS.snippet.md" ]]; then
  SNIPPET="$(cat "$REPO_ROOT/docs/integrations/AGENTS.snippet.md")"
else
  SNIPPET="$DEFAULT_SNIPPET"
fi

BIN_PATH="$BIN_DIR/fasttest"

install_binary() {
  if [[ "$UNINSTALL" -eq 1 ]]; then
    return 0
  fi

  local src_bin=""
  if [[ -n "$REPO_ROOT" ]]; then
    for cand in "$REPO_ROOT/.igel/target/release/fasttest" "$REPO_ROOT/target/release/fasttest"; do
      if [[ -x "$cand" ]]; then
        src_bin="$cand"
        break
      fi
    done
    if [[ "$SKIP_BUILD" -eq 0 ]]; then
      if command -v igl >/dev/null 2>&1; then
        echo "==> Building release binary with igl..."
        if [[ "$DRY_RUN" -eq 0 ]]; then
          (cd "$REPO_ROOT" && igl build --release -p fasttest)
          src_bin="$REPO_ROOT/.igel/target/release/fasttest"
        fi
      elif command -v cargo >/dev/null 2>&1; then
        echo "==> Building release binary with cargo..."
        if [[ "$DRY_RUN" -eq 0 ]]; then
          (cd "$REPO_ROOT" && cargo build --release -p fasttest)
          src_bin="$REPO_ROOT/target/release/fasttest"
        fi
      fi
    fi
  fi

  if [[ -z "$src_bin" && "$SKIP_BUILD" -eq 1 ]] && command -v fasttest >/dev/null 2>&1; then
    src_bin="$(command -v fasttest)"
  fi

  if [[ -z "$src_bin" && "$DRY_RUN" -eq 0 ]]; then
    if command -v cargo >/dev/null 2>&1; then
      echo "==> Installing fasttest via cargo install from GitHub..."
      cargo install --git "https://github.com/$REPO_SLUG.git" --locked fasttest
      local cargo_bin="${CARGO_HOME:-$HOME/.cargo}/bin/fasttest"
      if [[ -x "$cargo_bin" ]]; then
        src_bin="$cargo_bin"
      fi
    else
      echo "error: no local build found and neither igl nor cargo is available" >&2
      exit 1
    fi
  fi

  echo "==> Installing binary to $BIN_PATH"
  if [[ "$DRY_RUN" -eq 0 ]]; then
    mkdir -p "$BIN_DIR"
    if [[ "$src_bin" != "$BIN_PATH" ]]; then
      cp -f "$src_bin" "$BIN_PATH"
      chmod 0755 "$BIN_PATH"
    fi
  fi
}

integrate_agents() {
  if ! command -v python3 >/dev/null 2>&1; then
    echo "warning: python3 not found; skipping automatic agent config integration" >&2
    return 0
  fi

  FASTTEST_BIN_PATH="$BIN_PATH" \
  FASTTEST_SNIPPET="$SNIPPET" \
  FASTTEST_DRY_RUN="$DRY_RUN" \
  FASTTEST_UNINSTALL="$UNINSTALL" \
  FASTTEST_WITH_MCP="$WITH_MCP" \
  FASTTEST_WITH_INSTRUCTIONS="$WITH_INSTRUCTIONS" \
  python3 - <<'PY'
import json
import os
import re
import shutil
from pathlib import Path

home = Path.home()
bin_path = os.environ["FASTTEST_BIN_PATH"]
snippet = os.environ["FASTTEST_SNIPPET"].strip()
dry_run = os.environ["FASTTEST_DRY_RUN"] == "1"
uninstall = os.environ["FASTTEST_UNINSTALL"] == "1"
with_mcp = os.environ["FASTTEST_WITH_MCP"] == "1"
with_instr = os.environ["FASTTEST_WITH_INSTRUCTIONS"] == "1"

BEGIN_MARK = "<!-- fasttest:begin -->"
END_MARK = "<!-- fasttest:end -->"
BLOCK = f"{BEGIN_MARK}\n{snippet}\n{END_MARK}\n"
BLOCK_RE = re.compile(
    rf"\n?{re.escape(BEGIN_MARK)}.*?{re.escape(END_MARK)}\n?",
    re.DOTALL,
)

def has_cmd(name: str) -> bool:
    return shutil.which(name) is not None

def write_text(path: Path, text: str) -> None:
    if dry_run:
        return
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)

def upsert_markdown(path: Path) -> str:
    exists = path.exists()
    old = path.read_text() if exists else ""
    if uninstall:
        if not exists or BEGIN_MARK not in old:
            return "unchanged"
        new = BLOCK_RE.sub("\n", old).lstrip("\n")
        if new and not new.endswith("\n"):
            new += "\n"
        write_text(path, new)
        return "removed"
    if BEGIN_MARK in old:
        new = BLOCK_RE.sub("\n" + BLOCK, old)
        if not new.endswith("\n"):
            new += "\n"
        if new == old:
            return "unchanged"
        write_text(path, new)
        return "updated"
    sep = "\n" if old and not old.endswith("\n") else ""
    gap = "\n" if old.strip() else ""
    new = f"{old}{sep}{gap}{BLOCK}"
    write_text(path, new)
    return "added"

def upsert_json_mcp(path: Path, root_key: str = "mcpServers", entry: dict | None = None) -> str:
    exists = path.exists()
    if exists:
        try:
            data = json.loads(path.read_text() or "{}")
        except Exception as exc:
            return f"skipped (invalid JSON: {exc})"
    else:
        data = {}
    if not isinstance(data, dict):
        return "skipped (top-level JSON is not an object)"
    if entry is None:
        entry = {"command": bin_path, "args": ["mcp"]}
    if uninstall:
        servers = data.get(root_key)
        if isinstance(servers, dict) and "fasttest" in servers:
            del servers["fasttest"]
            write_text(path, json.dumps(data, indent=2) + "\n")
            return "removed"
        return "unchanged"
    servers = data.setdefault(root_key, {})
    if not isinstance(servers, dict):
        return f"skipped ({root_key} is not an object)"
    if servers.get("fasttest") == entry:
        return "unchanged"
    servers["fasttest"] = entry
    write_text(path, json.dumps(data, indent=2) + "\n")
    return "configured"

def upsert_codex_toml(path: Path) -> str:
    exists = path.exists()
    old = path.read_text() if exists else ""
    sec_re = re.compile(
        r"(?ms)^\[mcp_servers\.fasttest\]\n(?:(?!^\[).*\n?)*"
    )
    if uninstall:
        if not exists or not sec_re.search(old):
            return "unchanged"
        new = sec_re.sub("", old).rstrip() + "\n"
        write_text(path, new)
        return "removed"
    desired = (
        "[mcp_servers.fasttest]\n"
        f'command = "{bin_path}"\n'
        'args = ["mcp"]\n'
    )
    if sec_re.search(old):
        new = sec_re.sub(desired, old, count=1)
        if new == old:
            return "unchanged"
        write_text(path, new)
        return "updated"
    sep = "\n" if old and not old.endswith("\n") else ""
    gap = "\n" if old.strip() else ""
    write_text(path, f"{old}{sep}{gap}{desired}")
    return "configured"

agents = [
    {
        "name": "Claude Code",
        "detected": has_cmd("claude") or (home / ".claude").is_dir() or (home / ".claude.json").is_file(),
        "mcp": lambda: upsert_json_mcp(home / ".claude.json"),
        "instr": lambda: upsert_markdown(home / ".claude/CLAUDE.md"),
    },
    {
        "name": "Codex",
        "detected": has_cmd("codex") or (home / ".codex").is_dir(),
        "mcp": lambda: upsert_codex_toml(home / ".codex/config.toml"),
        "instr": lambda: upsert_markdown(home / ".codex/AGENTS.md"),
    },
    {
        "name": "Factory Droid",
        "detected": has_cmd("droid") or (home / ".factory").is_dir(),
        "mcp": lambda: upsert_json_mcp(home / ".factory/mcp.json"),
        "instr": lambda: upsert_markdown(home / ".factory/AGENTS.md"),
    },
    {
        "name": "Pi",
        "detected": has_cmd("pi") or (home / ".pi/agent").is_dir(),
        "mcp": lambda: upsert_json_mcp(home / ".pi/agent/mcp.json"),
        "instr": lambda: upsert_markdown(home / ".pi/agent/AGENTS.md"),
    },
    {
        "name": "Oh My Pi (omp)",
        "detected": has_cmd("omp") or (home / ".omp/agent").is_dir(),
        "mcp": lambda: upsert_json_mcp(home / ".omp/agent/mcp.json"),
        "instr": lambda: upsert_markdown(home / ".omp/agent/AGENTS.md"),
    },
    {
        "name": "Prime Agent",
        "detected": has_cmd("prime-agent") or (home / ".prime/agent").is_dir(),
        "mcp": lambda: upsert_json_mcp(home / ".prime/agent/mcp.json"),
        "instr": lambda: upsert_markdown(home / ".prime/agent/AGENTS.md"),
    },
    {
        "name": "Antigravity / Gemini",
        "detected": has_cmd("agy") or (home / ".gemini").is_dir(),
        "mcp": lambda: (
            upsert_json_mcp(home / ".gemini/antigravity/mcp_config.json")
            if (home / ".gemini/antigravity").is_dir()
            else (
                upsert_json_mcp(home / ".gemini/settings.json")
                if (home / ".gemini/settings.json").is_file()
                else "skipped (no mcp config dir)"
            )
        ),
        "instr": lambda: upsert_markdown(
            home / ".gemini/AGENTS.md"
            if (home / ".gemini/AGENTS.md").is_file()
            else home / ".gemini/GEMINI.md"
        ),
    },
    {
        "name": "OpenCode",
        "detected": has_cmd("opencode") or (home / ".config/opencode").is_dir(),
        "mcp": lambda: upsert_json_mcp(
            home / ".config/opencode/opencode.json",
            root_key="mcp",
            entry={"type": "local", "command": [bin_path, "mcp"]},
        ),
        "instr": lambda: upsert_markdown(home / ".config/opencode/AGENTS.md"),
    },
    {
        "name": "Cursor",
        "detected": (home / ".cursor").is_dir(),
        "mcp": lambda: upsert_json_mcp(home / ".cursor/mcp.json"),
        "instr": None,
    },
]

action_word = "Dry-run" if dry_run else ("Uninstall" if uninstall else "Integrate")
print(f"==> {action_word} agents:")
for a in agents:
    if not a["detected"]:
        print(f"  - {a['name']}: not detected (skipped)")
        continue
    mcp_res = a["mcp"]() if (with_mcp and a["mcp"]) else "skipped"
    instr_res = a["instr"]() if (with_instr and a["instr"]) else "skipped"
    print(f"  - {a['name']}: mcp={mcp_res}, instructions={instr_res}")
PY
}

install_binary
integrate_agents

if [[ "$UNINSTALL" -eq 0 && ":$PATH:" != *":$BIN_DIR:"* ]]; then
  echo "note: add $BIN_DIR to PATH (e.g. export PATH=\"$BIN_DIR:\$PATH\")"
fi
