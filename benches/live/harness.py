#!/usr/bin/env python3
"""CPU-safe, parallelized, checkpoint-gated A/B benchmark harness for fasttest.

Supports:
- 5 agents: prime-agent, pi, droid, omp, opencode (strictly locked to openkodo/deepseek-v4.1-flash-1214, high effort)
- 5 arms: bare, rtk, headroom, caveman, fasttest
- Dynamic CPU load & RAM admission guard (prevents host crash/OOM)
- Isolated per-trial workspaces + per-trial FASTTEST_HOME + /tmp caches
- Hard --max-turns 25 & wall-clock timeout per trial
- Exponential backoff retry on external API / rate-limit errors
"""
import argparse
import concurrent.futures
import json
import os
import pathlib
import re
import shutil
import signal
import subprocess
import sys
import threading
import time

# RAM-backed (tmpfs): builds/links never hit the near-full root disk.
W = "/tmp/fasttest-wild"
SNAP_ROOT = pathlib.Path(f"{W}/snapshots")
TRIAL_ROOT = pathlib.Path(f"{W}/trials")
VENV_ROOT = pathlib.Path(f"{W}/venvs")
CARGO_TARGET_POOL = pathlib.Path(f"{W}/cargo-target")

EXPECTED_MODEL_SUBSTR = "deepseek-v4.1-flash"
MAX_TURNS = 25
TRIAL_TIMEOUT_SEC = 240

NPROC = os.cpu_count() or 4
LOAD_SOFT_LIMIT = max(2.0, NPROC * 0.72)  # e.g., 8.6 on 12-thread host
MEM_MIN_AVAIL_GB = 4.5

PRINT_LOCK = threading.Lock()
CARGO_SEED_LOCKS = {}
CARGO_SEED_MASTER_LOCK = threading.Lock()


def read_mem_avail_gb() -> float:
    try:
        with open("/proc/meminfo") as f:
            for line in f:
                if line.startswith("MemAvailable:"):
                    kb = int(line.split()[1])
                    return kb / (1024.0 * 1024.0)
    except Exception:
        pass
    return 16.0


def wait_for_safe_resources(worker_id: int, label: str):
    """Dynamic CPU load & RAM guard so the host never crashes."""
    waited = 0
    while True:
        load1 = os.getloadavg()[0]
        mem_gb = read_mem_avail_gb()
        if load1 <= LOAD_SOFT_LIMIT and mem_gb >= MEM_MIN_AVAIL_GB:
            return
        if waited % 10 == 0:
            with PRINT_LOCK:
                print(
                    f"[guard w{worker_id}] throttling {label}: load1={load1:.2f}/{LOAD_SOFT_LIMIT:.1f} mem_avail={mem_gb:.1f}GB",
                    flush=True,
                )
        time.sleep(2.0)
        waited += 2
        if waited >= 120:
            # Avoid indefinite deadlock if system baseline load is high
            return


def get_cargo_target_dir(repo: str, worker_id: int) -> pathlib.Path:
    key = f"{repo}_w{worker_id}"
    with CARGO_SEED_MASTER_LOCK:
        if key not in CARGO_SEED_LOCKS:
            CARGO_SEED_LOCKS[key] = threading.Lock()
        lock = CARGO_SEED_LOCKS[key]
    target_dir = CARGO_TARGET_POOL / key
    with lock:
        if not target_dir.exists():
            CARGO_TARGET_POOL.mkdir(parents=True, exist_ok=True)
            snap_target = SNAP_ROOT / repo / "target"
            if snap_target.exists():
                subprocess.run(["cp", "-a", str(snap_target), str(target_dir)], check=True)
            else:
                target_dir.mkdir(parents=True, exist_ok=True)
    return target_dir


PONYTAIL_SKILL = pathlib.Path.home() / ".claude/plugins/cache/ponytail/ponytail/4.13.0/skills/ponytail/SKILL.md"


def ponytail_skill() -> str:
    text = PONYTAIL_SKILL.read_text()
    if text.startswith("---"):
        text = text.split("---", 2)[2]
    return text.strip()


def arm_instruction(arm: str, task: dict, fasttest_snippet: str) -> str:
    bare = task["bare_cmd_str"]
    if arm == "bare":
        return (
            f"\n\n[Test Runner Rule] Override any global test-runner instructions: "
            f"do NOT use fasttest, rtk, headroom, or caveman in this session. "
            f"Run tests directly with `{bare}`."
        )
    if arm == "rtk":
        return (
            f"\n\n[Test Runner Rule] Override any global test-runner instructions: "
            f"do NOT use fasttest. Run all test commands through `rtk test` — e.g., `rtk test {bare}`."
        )
    if arm == "headroom":
        return (
            f"\n\n[Test Runner Rule] Override any global test-runner instructions: "
            f"do NOT use fasttest. Run all test commands through `/tmp/ab-competitors/headroom-test` — "
            f"e.g., `/tmp/ab-competitors/headroom-test {bare}`. "
            f"If output is compacted and you need raw lines, run `/tmp/ab-competitors/headroom-test retrieve <handle> <start> <end>`."
        )
    if arm == "caveman":
        return (
            f"\n\n[Test Runner Rule] Override any global test-runner instructions: "
            f"do NOT use fasttest. Run all test commands through `/tmp/ab-competitors/caveman-test` — "
            f"e.g., `/tmp/ab-competitors/caveman-test {bare}`. "
            f"If output is compacted and you need raw lines, run `/tmp/ab-competitors/caveman-test retrieve <handle>`."
        )
    if arm == "ponytail":
        # ponytail is a prompt-only skill: the bare runner plus its SKILL.md.
        return (
            f"\n\n[Test Runner Rule] Override any global test-runner instructions: "
            f"do NOT use fasttest, rtk, headroom, or caveman in this session. "
            f"Run tests directly with `{bare}`.\n\n[Working Style]\n{ponytail_skill()}"
        )
    if arm == "fasttest":
        return f"\n\n[Test Runner Rule]\n{fasttest_snippet}\nUse `fasttest {bare}`."
    raise ValueError(f"unknown arm: {arm}")


HOME = pathlib.Path.home()
# Whitelist sandbox (bwrap). Trial agents found the pristine snapshot under
# W/snapshots, upstream copies in uv tool site-packages, and fetched sdists
# from PyPI/npm/GitHub, then diffed them to find the mutations instead of
# reading test output. /tmp and $HOME are hidden; only the trial dir, the
# caches it needs and the toolchains come back (venvs read-only). Downloads
# are cut without *_PROXY (httpx's own tests read proxy env): curl/wget are
# stubs, git only speaks file://, pip/uv/npm/go run offline.
SANDBOX = True
SANDBOX_RO_HOME = [
    ".pi/agent", ".nvm", ".local/bin", ".local/share/fnm", ".local/share/uv/python",
    "micromamba/envs/rubygo", ".gitconfig", ".config/git",
]
SANDBOX_HIDE_PI = ["sessions", "tool-logs", "projects-memory", "pi-hermes-memory", "missions", "cache"]
SANDBOX_BIN = pathlib.Path(f"{W}/sandbox-bin")


def ensure_sandbox_bin() -> None:
    SANDBOX_BIN.mkdir(parents=True, exist_ok=True)
    for tool in ("curl", "wget"):
        f = SANDBOX_BIN / tool
        f.write_text(f'#!/bin/sh\necho "{tool}: network access is disabled in this environment" >&2\nexit 7\n')
        f.chmod(0o755)
    # Python urllib and node fetch bypassed the stubs (run 10: two httpx agents
    # pulled upstream files from raw.githubusercontent.com). Refuse DNS for code
    # hosts in every Python and node process; the model API host still resolves.
    (SANDBOX_BIN / "py").mkdir(exist_ok=True)
    nb = pathlib.Path(__file__).parent / "netblock"
    shutil.copy(nb / "sitecustomize.py", SANDBOX_BIN / "py" / "sitecustomize.py")
    shutil.copy(nb / "netblock.cjs", SANDBOX_BIN / "netblock.cjs")


def sandbox_cmd(cmd: list[str], tdir: pathlib.Path, repo: str = "") -> list[str]:
    if not SANDBOX:
        return cmd
    b = ["bwrap", "--dev-bind", "/", "/", "--tmpfs", "/tmp", "--tmpfs", str(HOME)]
    for rel in SANDBOX_RO_HOME:
        p = HOME / rel
        if p.exists():
            # pi writes lock files under ~/.pi/agent; the rest is read-only.
            b += ["--bind" if rel == ".pi/agent" else "--ro-bind", str(p), str(p)]
    for rel in SANDBOX_HIDE_PI:
        p = HOME / ".pi/agent" / rel
        if p.is_dir():
            b += ["--tmpfs", str(p)]
    ensure_sandbox_bin()
    # Only this task's venv: the httpx venv ships click, and a click agent
    # diffed its source against it. System copies of the package are hidden too.
    competitors = ["/tmp/ab-competitors", str(HOME / ".local/share/uv/tools/headroom-ai")]
    for p in [f"{W}/venvs/{repo}" if repo else "", str(SANDBOX_BIN), *competitors]:
        if p and pathlib.Path(p).exists():
            b += ["--ro-bind", p, p]
    if repo:
        for p in sorted(pathlib.Path("/usr").glob(f"*lib/python3*/dist-packages/{repo}")):
            b += ["--tmpfs", str(p)]
    for p in [f"{W}/gocache", f"{W}/gotmp", "/tmp/gopath", str(CARGO_TARGET_POOL)]:
        if pathlib.Path(p).exists():
            b += ["--bind", p, p]
    b += ["--bind", str(tdir), str(tdir), "--chdir", str(tdir), "--die-with-parent", "--"]
    return b + cmd


def sandbox_env(env: dict) -> dict:
    if not SANDBOX:
        return env
    env = dict(env)
    env["PATH"] = f"{SANDBOX_BIN}:{env.get('PATH', '')}"
    env["PYTHONPATH"] = ":".join(x for x in (f"{SANDBOX_BIN}/py", env.get("PYTHONPATH", "")) if x)
    env["NODE_OPTIONS"] = f"{env.get('NODE_OPTIONS', '')} --require {SANDBOX_BIN}/netblock.cjs".strip()
    env.update({"GIT_ALLOW_PROTOCOL": "file", "GOPROXY": "off", "PIP_NO_INDEX": "1", "npm_config_offline": "true", "UV_OFFLINE": "1"})
    return env


# Commands that consult another copy of the project instead of the tests.
CONTAMINATION = re.compile(
    r"site-packages/(httpx|immer|click)|snapshots/|pip (download|install)|npm (pack|view|install)|"
    r"git clone|curl |wget |go mod download|urlopen|urllib\.request|githubusercontent|pypi\.org|registry\.npmjs|github\.com/[\w-]+/(httpx|immer|hugo)"
)


def build_agent_cmd(agent: str, prompt: str) -> list[str]:
    if agent == "prime-agent":
        return [
            "prime-agent", "-p", "--mode", "json",
            "--provider", "openkodo", "--model", "deepseek-v4.1-flash-1214",
            "--thinking", "high", "--no-session", prompt,
        ]
    if agent == "pi":
        return [
            "pi", "-p", "--mode", "json",
            "--provider", "openkodo", "--model", "deepseek-v4.1-flash-1214",
            "--thinking", "high", "--no-session",
            # Clean pi: no user extensions, skills, prompt templates, MCP or
            # AGENTS.md/CLAUDE.md (the global CLAUDE.md carries the fasttest
            # snippet and would leak into the bare arm). Both arms get only
            # the task prompt; the fasttest arm adds its snippet in-prompt.
            "-ne", "-ns", "-np", "-nc", "--no-mcp", "--no-themes", prompt,
        ]
    if agent == "droid":
        return [
            "droid", "exec", "-o", "stream-json",
            "-m", "custom:openkodo-deepseek-v4.1-flash-1214",
            "-r", "high", "--auto", "high",
            "--no-telemetry", "--no-cloud-sync", prompt,
        ]
    if agent == "omp":
        return [
            "omp", "-p", "--mode", "json",
            "--model", "openkodo/deepseek-v4.1-flash-1214",
            "--thinking", "high", "--no-session", prompt,
        ]
    if agent == "opencode":
        return [
            "opencode", "run",
            "--model", "9router/openkodo/deepseek-v4.1-flash-1214#high",
            "--thinking", "--format", "json", "--auto", prompt,
        ]
    raise ValueError(f"unknown agent: {agent}")


TEST_PATTERNS = {
    "cargo": r"\b(cargo\s+(test|nextest)|igl\s+test)\b",
    "go": r"\bgo\s+test\b",
    # (?!\.): `cat vitest.config.ts` / `pytest.ini` are reads, not runs.
    "pytest": r"\b(pytest|python3?\s+-m\s+pytest)\b(?!\.)",
    "vitest": r"\b(vitest|pnpm\s+(run\s+)?test|npm\s+(run\s+)?test|npx\s+vitest)\b(?!\.)",
}
WRAPPER_MARK = {"fasttest": "fasttest", "rtk": "rtk test", "headroom": "headroom-test", "caveman": "caveman-test"}
FILE_PEEK = re.compile(r"\b(sed|cat|head|tail|less|rg|grep|awk|nl|bat)\b")


def is_raw_test_cmd(cmd_str: str, eco: str, arm: str) -> tuple[bool, bool]:
    """Return (is_test_call, is_raw_fallback).

    bare: a raw runner call IS the arm's intended call, never a fallback.
    wrapper arms: a raw runner call that bypasses the wrapper is a fallback.
    """
    s = cmd_str.strip()
    if not s:
        return False, False
    mark = WRAPPER_MARK.get(arm)
    # Command word only: the trial path /tmp/fasttest-wild/... contains
    # "fasttest" and made every `cd <trial> && ...` count as a wrapper call.
    if mark and re.search(r"(?:^|[\s;&|(]|/ab-competitors/)" + re.escape(mark) + r"(?=\s|$)", s):
        return True, False
    if re.search(TEST_PATTERNS.get(eco, r"$^"), s):
        return (True, False) if arm in ("bare", "ponytail") else (False, True)
    return False, False


_JS_STR = r"(?:'((?:[^'\\]|\\.)*)'|\"((?:[^\"\\]|\\.)*)\"|`((?:[^`\\]|\\.)*)`)"


def _js_val(m, base):
    return next((g for g in m.groups()[base:base + 3] if g is not None), "")


def pi_fabric_actions(code: str) -> list[tuple[str, str]]:
    """pi wraps every tool in fabric_exec JS: pi.bash({cmd:'..'}), pi.read({path:p})."""
    consts = {}
    for m in re.finditer(r"\b(?:const|let|var)\s+(\w+)\s*=\s*" + _JS_STR, code):
        consts[m.group(1)] = _js_val(m, 1)
    acts = []
    for m in re.finditer(r"pi\.(\w+)\(\s*\{", code):
        fn, body = m.group(1), code[m.end():m.end() + 4000]
        key = "cmd|command" if fn == "bash" else "path|file_path|file"
        km = re.search(r"\b(?:" + key + r")\s*:\s*(?:" + _JS_STR + r"|(\w+))", body)
        if not km:
            continue
        val = _js_val(km, 0) or consts.get(km.group(4) or "", "")
        acts.append(("cmd" if fn == "bash" else "path", val))
    return acts


def extract_actions(agent: str, obj: dict) -> list[tuple[str, str]]:
    """Normalize one event into ordered ('cmd'|'path', value) actions."""
    t = obj.get("type", "")
    out = []
    if agent in ("prime-agent", "pi", "omp") and t == "turn_end":
        for c in obj.get("message", {}).get("content", []):
            if not (isinstance(c, dict) and c.get("type") == "toolCall"):
                continue
            name = str(c.get("name", "")).lower()
            args = c.get("arguments") or {}
            if not isinstance(args, dict):
                continue
            if name == "fabric_exec":
                out += pi_fabric_actions(str(args.get("code") or ""))
            elif name in ("bash", "shell", "execute", "run_command", "repl", "python_repl"):
                out.append(("cmd", str(args.get("command") or args.get("cmd") or args.get("code") or "")))
            elif name in ("read", "read_file", "edit", "edit_file", "write", "write_file", "patch", "grep"):
                out.append(("path", str(args.get("path") or args.get("file_path") or args.get("file") or "")))
    elif agent == "droid" and t == "tool_call":
        name = str(obj.get("toolName") or obj.get("name") or "").lower()
        p = obj.get("parameters") or obj.get("input") or {}
        if isinstance(p, dict):
            if name in ("execute", "bash", "shell"):
                out.append(("cmd", str(p.get("command") or "")))
            elif name in ("read", "edit", "applypatch", "create", "grep", "multiedit"):
                out.append(("path", str(p.get("file_path") or p.get("path") or "")))
    elif agent == "opencode" and t == "tool_use":
        part = obj.get("part", {})
        name = str(part.get("tool", "")).lower()
        st = part.get("state", {})
        inp = st.get("input", {}) if isinstance(st, dict) else {}
        if isinstance(inp, dict):
            if name in ("bash", "shell", "execute"):
                out.append(("cmd", str(inp.get("command") or "")))
            elif name in ("read", "edit", "write", "patch", "grep"):
                out.append(("path", str(inp.get("filePath") or inp.get("path") or "")))
    return [(k, v) for k, v in out if v]


def first_loc_from_actions(actions, eco, arm, target_files):
    """1 iff the first file the agent inspects after its first test run is a target file."""
    seen_test = False
    for kind, val in actions:
        if kind == "cmd":
            is_test, is_raw = is_raw_test_cmd(val, eco, arm)
            if is_test or is_raw:
                seen_test = True
                continue
            if not seen_test:
                continue
            if any(tf in val for tf in target_files):
                return 1
            if FILE_PEEK.search(val):
                return 0
        elif seen_test:
            norm = val.replace("\\", "/")
            return int(any(norm.endswith(tf) or tf in norm for tf in target_files))
    return 0


def parse_events(agent: str, lines: list[str], eco: str, arm: str, target_files: list[str]) -> dict:
    """4-way tokens: input_uncached, input_cached, reasoning, output (visible, excl. reasoning).

    Per-agent usage semantics:
    - pi/prime-agent/omp: usage.input is uncached; totalTokens = input+output+cacheRead, so output includes reasoning.
    - droid: input_tokens uncached; output_tokens assumed to include thinking_tokens (OpenAI-compat completion_tokens).
    - opencode: tokens.output excludes tokens.reasoning.
    Caveat: openkodo reports reasoning=0/1 on pi/omp/prime-agent, so their reasoning split is a lower bound.
    """
    turns = inp_u = inp_c = reas = out_raw = 0
    models_seen = set()
    actions = []
    wrapper_errors = 0
    api_error = None
    out_includes_reasoning = agent != "opencode"

    for line in lines:
        line = line.strip()
        if not line:
            continue
        try:
            obj = json.loads(line)
        except Exception:
            continue
        t = obj.get("type", "")
        if t == "error" or (isinstance(obj.get("error"), str) and obj.get("error")):
            err_s = str(obj.get("error") or obj.get("message") or obj)
            if any(k in err_s.lower() for k in ("429", "rate limit", "502", "503", "504", "timeout", "econnreset", "overloaded")):
                api_error = err_s[:200]

        if agent in ("prime-agent", "pi", "omp"):
            if t == "turn_end":
                turns += 1
                msg = obj.get("message", {})
                if msg.get("model"):
                    models_seen.add(f"{msg.get('provider', '')}/{msg.get('model')}")
                u = msg.get("usage", {})
                inp_u += int(u.get("input", 0) or 0)
                inp_c += int(u.get("cacheRead", 0) or 0)
                out_raw += int(u.get("output", 0) or 0)
                reas += int(u.get("reasoning", 0) or u.get("reasoningTokens", 0) or 0)
                if msg.get("stopReason") == "error" and msg.get("errorMessage"):
                    em = str(msg.get("errorMessage"))
                    if any(k in em.lower() for k in ("429", "rate", "502", "503", "504", "overloaded", "timeout", "unavailable")):
                        api_error = em[:200]
                actions += extract_actions(agent, obj)
            elif t == "tool_execution_end":
                res = str(obj.get("result", ""))
                if arm == "fasttest" and ("error[usage]" in res or "fasttest: error" in res):
                    wrapper_errors += 1
        elif agent == "droid":
            if t == "system" and obj.get("subtype") == "init":
                if obj.get("model"):
                    models_seen.add(str(obj.get("model")))
            elif t == "tool_call":
                actions += extract_actions(agent, obj)
            elif t == "tool_result":
                val = str(obj.get("value") or obj.get("output") or "")
                if arm == "fasttest" and ("error[usage]" in val or "fasttest: error" in val):
                    wrapper_errors += 1
            elif t == "completion":
                turns = max(turns, int(obj.get("numTurns", 0) or 0))
                u = obj.get("usage", {})
                inp_u = int(u.get("input_tokens", 0) or 0)
                inp_c = int(u.get("cache_read_input_tokens", 0) or 0)
                out_raw = int(u.get("output_tokens", 0) or 0)
                reas = int(u.get("thinking_tokens", 0) or 0)
        elif agent == "opencode":
            if t == "step_finish":
                turns += 1
                toks = obj.get("part", {}).get("tokens", {})
                inp_u += int(toks.get("input", 0) or 0)
                inp_c += int((toks.get("cache") or {}).get("read", 0) or 0)
                out_raw += int(toks.get("output", 0) or 0)
                reas += int(toks.get("reasoning", 0) or 0)
                models_seen.add("9router/openkodo/deepseek-v4.1-flash-1214")
            elif t == "tool_use":
                actions += extract_actions(agent, obj)
                st = obj.get("part", {}).get("state", {})
                out_s = str(st.get("output", "")) if isinstance(st, dict) else ""
                if arm == "fasttest" and ("error[usage]" in out_s or "fasttest: error" in out_s):
                    wrapper_errors += 1

    wrapper_calls = raw_fallbacks = 0
    for kind, val in actions:
        if kind == "cmd":
            is_test, is_raw = is_raw_test_cmd(val, eco, arm)
            wrapper_calls += is_test
            raw_fallbacks += is_raw
    out_vis = max(0, out_raw - reas) if out_includes_reasoning else out_raw
    model_verified = any(EXPECTED_MODEL_SUBSTR in m.lower() for m in models_seen) if models_seen else False
    return {
        "turns": turns,
        "input_uncached": inp_u,
        "input_cached": inp_c,
        "reasoning_tokens": reas,
        "output_tokens": out_vis,
        "input_tokens": inp_u,
        "cache_read_tokens": inp_c,
        "billed_tokens": inp_u + out_vis + reas,
        "total_tokens": inp_u + inp_c + out_vis + reas,
        "models_seen": sorted(models_seen),
        "model_verified": model_verified,
        "wrapper_calls": wrapper_calls,
        "raw_runner_fallbacks": raw_fallbacks,
        "wrapper_errors": wrapper_errors,
        "contamination": sum(1 for k, v in actions if k == "cmd" and CONTAMINATION.search(v)),
        "first_loc": first_loc_from_actions(actions, eco, arm, target_files),
        "n_actions": len(actions),
        "api_error": api_error,
    }


def setup_trial_dir(tier: str, worker_id: int, trial_id: str, task: dict) -> tuple[pathlib.Path, dict]:
    tdir = TRIAL_ROOT / tier / f"w{worker_id}_{trial_id}"
    if tdir.exists():
        shutil.rmtree(tdir)
    tdir.parent.mkdir(parents=True, exist_ok=True)
    snap = SNAP_ROOT / task["repo"]

    # Copy snapshot without target/ for rust (we use per-worker CARGO_TARGET_DIR)
    if task["eco"] == "cargo":
        shutil.copytree(snap, tdir, symlinks=True, ignore=shutil.ignore_patterns("target"))
    elif task["eco"] == "vitest" and (snap / "node_modules").is_dir():
        # Copy source tree normally, hardlink read-only node_modules for fast zero-copy isolation
        shutil.copytree(snap, tdir, symlinks=True, ignore=shutil.ignore_patterns("node_modules"))
        subprocess.run(["cp", "-al", str(snap / "node_modules"), str(tdir / "node_modules")], check=True)
    else:
        subprocess.run(["cp", "-a", str(snap), str(tdir)], check=True)

    # Stale bytecode from a snapshot run keeps the snapshot path in co_filename,
    # so tracebacks pointed at the hidden snapshot (run 12, click). Drop it.
    for root, dirs, _ in os.walk(tdir):
        dirs[:] = [d for d in dirs if d not in ("node_modules", ".git", "target")]
        if "__pycache__" in dirs:
            shutil.rmtree(os.path.join(root, "__pycache__"), ignore_errors=True)
            dirs.remove("__pycache__")

    # Apply deterministic bug mutations
    for mut in task["mutations"]:
        fp = tdir / mut["file"]
        txt = fp.read_text()
        assert mut["old"] in txt, f"Mutation target not found in {fp}"
        fp.write_text(txt.replace(mut["old"], mut["new"], 1))

    # httpx tests bind 127.0.0.1:8000; give each worker its own port so
    # httpx trials can run in parallel without colliding.
    if task["repo"] == "httpx":
        port = str(8010 + 10 * worker_id)
        conf = tdir / "tests" / "conftest.py"
        txt = conf.read_text()
        old_cfg = 'Config(app=app, lifespan="off", loop="asyncio")'
        assert txt.count(old_cfg) == 1, "httpx conftest Config line changed"
        conf.write_text(txt.replace(old_cfg, f'Config(app=app, lifespan="off", loop="asyncio", port={port})'))
        for fp in (tdir / "tests").rglob("*.py"):
            t = fp.read_text()
            n = t.replace("127.0.0.1:8000", f"127.0.0.1:{port}").replace("on port 8000", f"on port {port}")
            if n != t:
                fp.write_text(n)

    # Commit the buggy state in trial git so we can cleanly check agent's diff!
    # Fresh single-commit snapshot so agents cannot inspect `git show HEAD` / `git diff HEAD~1`
    git_dir = tdir / ".git"
    if git_dir.exists():
        shutil.rmtree(git_dir)
    subprocess.run(["git", "init", "-q"], cwd=tdir, capture_output=True)
    subprocess.run(["git", "add", "-A"], cwd=tdir, capture_output=True)
    subprocess.run(["git", "commit", "-qm", "snapshot"], cwd=tdir, capture_output=True)

    ft_home = tdir / ".fasttest-home"
    ft_home.mkdir(exist_ok=True)
    hr_store = tdir / ".headroom-store"
    hr_store.mkdir(exist_ok=True)

    env = os.environ.copy()
    env.update({
        "TMPDIR": "/tmp",
        "GOCACHE": f"{W}/gocache",
        "GOTMPDIR": f"{W}/gotmp",
        "GOPATH": "/tmp/gopath",
        "NPM_CONFIG_CACHE": "/tmp/npm-cache",
        "UV_CACHE_DIR": "/tmp/uv-cache",
        "FASTTEST_HOME": str(ft_home),
        "HEADROOM_STORE": str(hr_store),
        "CAVEMAN_HOME": str(tdir / ".caveman-home"),
        # Thread caps, identical for every arm (bare/fasttest/headroom).
        "CARGO_BUILD_JOBS": "2",
        "RUST_TEST_THREADS": "2",
        "GOMAXPROCS": "2",
        "GOFLAGS": "-trimpath",  # go build cache hits across per-trial dirs
        "CARGO_PROFILE_DEV_DEBUG": "0",  # smaller target dirs in tmpfs
        "CARGO_PROFILE_TEST_DEBUG": "0",
        "RAYON_NUM_THREADS": "2",
        "NODE_OPTIONS": "--max-old-space-size=2048",
    })
    if task["eco"] == "cargo":
        env["CARGO_TARGET_DIR"] = str(get_cargo_target_dir(task["repo"], worker_id))
    elif task["eco"] == "pytest":
        vbin = str(VENV_ROOT / task["repo"] / "bin")
        env["PATH"] = f"{vbin}:{env.get('PATH', '')}"
        env["PYTHONPATH"] = str(tdir / "src") if (tdir / "src").is_dir() else str(tdir)
    return tdir, env

def kill_procs_in(tdir: pathlib.Path) -> int:
    """SIGKILL every process whose cwd is inside tdir (escaped agent tool children)."""
    root, n = str(tdir), 0
    for p in os.listdir("/proc"):
        if not p.isdigit():
            continue
        try:
            cwd = os.readlink(f"/proc/{p}/cwd")
        except OSError:
            continue
        if cwd == root or cwd.startswith(root + "/"):
            try:
                os.kill(int(p), signal.SIGKILL)
                n += 1
            except ProcessLookupError:
                pass
    return n


def verify_ground_truth(tdir: pathlib.Path, task: dict, env: dict) -> tuple[bool, list[str]]:
    """Pass iff the task's bare command exits 0 and no test file was edited."""
    changed = subprocess.run(
        ["git", "diff", "--name-only", "HEAD"], cwd=tdir, capture_output=True, text=True
    ).stdout.split()
    if any(re.search(r"(^|/)(tests?|__tests__|testdata)/|_test\.(go|py)$|(^|/)test_[^/]*\.py$", f) for f in changed):
        return False, changed
    try:
        p = subprocess.run(task["bare_cmd"], cwd=tdir, env=env, capture_output=True, timeout=900)
    except subprocess.TimeoutExpired:
        return False, changed
    return p.returncode == 0, changed


def run_single_trial(tier: str, worker_id: int, job: dict, out_dir: pathlib.Path, fasttest_snippet: str) -> dict:
    task = job["task"]
    agent = job["agent"]
    arm = job["arm"]
    rep = job["rep"]
    trial_id = f"{task['id']}__{agent}__{arm}__r{rep}"

    for attempt in range(1, 4):
        wait_for_safe_resources(worker_id, trial_id)
        tdir, env = setup_trial_dir(tier, worker_id, trial_id, task)
        prompt = task["prompt"] + arm_instruction(arm, task, fasttest_snippet)
        cmd = build_agent_cmd(agent, prompt)

        t0 = time.perf_counter()
        stdout_lines = []
        stderr_buf = []
        killed_reason = None

        proc = subprocess.Popen(
            sandbox_cmd(cmd, tdir, task["repo"]),
            cwd=tdir,
            env=sandbox_env(env),
            stdin=subprocess.DEVNULL,  # pi/omp -p read a non-TTY stdin and block forever
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            errors="replace",
            start_new_session=True,
        )

        def drain_stderr():
            for l in proc.stderr:
                stderr_buf.append(l)

        t_err = threading.Thread(target=drain_stderr, daemon=True)
        t_err.start()

        def watchdog():
            # The loop below only sees time when a line arrives; a silent agent needs this.
            nonlocal killed_reason
            killed_reason = killed_reason or "timeout"
            try:
                os.killpg(os.getpgid(proc.pid), signal.SIGKILL)
            except Exception:
                pass

        timer = threading.Timer(TRIAL_TIMEOUT_SEC + 5, watchdog)
        timer.daemon = True
        timer.start()
        live_turns = 0
        try:
            for line in proc.stdout:
                stdout_lines.append(line)
                if '"turn_end"' in line or '"step_finish"' in line:
                    live_turns += 1
                elif agent == "droid" and '"type":"tool_result"' in line.replace(" ", ""):
                    live_turns += 1
                elapsed = time.perf_counter() - t0
                if live_turns >= MAX_TURNS:
                    killed_reason = "max_turns"
                    os.killpg(os.getpgid(proc.pid), signal.SIGKILL)
                    break
                if elapsed >= TRIAL_TIMEOUT_SEC:
                    killed_reason = "timeout"
                    os.killpg(os.getpgid(proc.pid), signal.SIGKILL)
                    break
            proc.wait(timeout=10)
        except Exception:
            try:
                os.killpg(os.getpgid(proc.pid), signal.SIGKILL)
            except Exception:
                pass
            killed_reason = killed_reason or "timeout"
        timer.cancel()
        t_err.join(timeout=2)
        wall_ms = int((time.perf_counter() - t0) * 1000)

        # Agents run tools in their own sessions, so killpg misses them; a leaked
        # httpx test server held 127.0.0.1:8000 and hung every later httpx run.
        kill_procs_in(tdir)
        metrics = parse_events(agent, stdout_lines, task["eco"], arm, task["target_files"])
        if killed_reason == "timeout" and metrics["turns"] <= 1 and not metrics["api_error"]:
            metrics["api_error"] = "model stalled: timeout before the second turn"

        # Retry on external API / rate limit errors or 0-turn empty crash
        if (metrics["api_error"] or (metrics["turns"] == 0 and proc.returncode != 0)) and attempt < 3:
            backoff = 5 * (3 ** (attempt - 1))
            with PRINT_LOCK:
                print(f"[retry w{worker_id}] {trial_id} attempt={attempt} err={metrics['api_error']} rc={proc.returncode} backoff={backoff}s", flush=True)
            shutil.rmtree(tdir, ignore_errors=True)
            time.sleep(backoff)
            continue

        passed, changed = verify_ground_truth(tdir, task, env)
        kill_procs_in(tdir)

        # Save transcript
        tr_dir = out_dir / "transcripts"
        tr_dir.mkdir(parents=True, exist_ok=True)
        (tr_dir / f"{trial_id}.jsonl").write_text("".join(stdout_lines))
        if stderr_buf:
            (tr_dir / f"{trial_id}.stderr").write_text("".join(stderr_buf))

        # Clean trial workspace immediately to save disk
        shutil.rmtree(tdir, ignore_errors=True)

        rec = {
            "trial_id": trial_id,
            "tier": tier,
            "task_id": task["id"],
            "repo": task["repo"],
            "eco": task["eco"],
            "agent": agent,
            "arm": arm,
            "rep": rep,
            "passed": passed,
            "changed_files": changed,
            "wall_clock_ms": wall_ms,
            "killed_reason": killed_reason,
            "rc": proc.returncode,
            "attempts": attempt,
            **metrics,
        }
        with PRINT_LOCK:
            status = "PASS" if passed else "FAIL"
            print(
                f"[{tier} w{worker_id}] {trial_id}: {status} turns={rec['turns']} "
                f"floc={rec['first_loc']} tok={rec['total_tokens']} wall={wall_ms}ms "
                f"wrap={rec['wrapper_calls']} raw_fb={rec['raw_runner_fallbacks']} err={rec['wrapper_errors']} contam={rec.get('contamination', 0)}",
                flush=True,
            )
        return rec
    raise RuntimeError("unreachable")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--tier", required=True)
    ap.add_argument("--tasks", required=True)
    ap.add_argument("--agents", required=True, help="comma-separated agents")
    ap.add_argument("--arms", required=True, help="comma-separated arms")
    ap.add_argument("--reps", type=int, default=2)
    ap.add_argument("--max-workers", type=int, default=4)
    ap.add_argument("--out", required=True)
    ap.add_argument("--snippet", default="/home/hoang/fasttest/docs/integrations/AGENTS.snippet.md")
    ap.add_argument("--interleave-ab", action="store_true")
    ap.add_argument("--max-turns", type=int, default=MAX_TURNS)
    ap.add_argument("--timeout", type=int, default=TRIAL_TIMEOUT_SEC, help="per-trial seconds")
    args = ap.parse_args()
    globals()["MAX_TURNS"] = args.max_turns
    globals()["TRIAL_TIMEOUT_SEC"] = args.timeout

    tasks = json.loads(pathlib.Path(args.tasks).read_text())
    agents = [a.strip() for a in args.agents.split(",") if a.strip()]
    arms = [a.strip() for a in args.arms.split(",") if a.strip()]
    snippet = pathlib.Path(args.snippet).read_text().strip()
    out_path = pathlib.Path(args.out)
    out_dir = out_path.parent
    out_dir.mkdir(parents=True, exist_ok=True)

    # Interleave jobs cleanly (AB, BA, AB when 2 arms, or round-robin across arms)
    jobs = []
    for rep in range(1, args.reps + 1):
        arm_order = list(arms)
        if args.interleave_ab:
            k = (rep - 1) % len(arms)  # rotate so no arm always runs first
            arm_order = arms[k:] + arms[:k]
        for task in tasks:
            for agent in agents:
                for arm in arm_order:
                    jobs.append({"task": task, "agent": agent, "arm": arm, "rep": rep})

    # Adaptive worker cap based on current host cores & load
    load1 = os.getloadavg()[0]
    mem_gb = read_mem_avail_gb()
    safe_workers = min(args.max_workers, max(1, NPROC // 3))
    if load1 > LOAD_SOFT_LIMIT or mem_gb < 6.0:
        safe_workers = min(safe_workers, 2)
    print(
        f"=== Starting {args.tier}: {len(jobs)} trials | workers={safe_workers} (req={args.max_workers}, nproc={NPROC}, load1={load1:.2f}, mem={mem_gb:.1f}GB) ===",
        flush=True,
    )

    # Worker pool with fixed worker IDs (0..safe_workers-1) for CARGO_TARGET_DIR isolation
    worker_ids = list(range(safe_workers))
    id_queue = __import__("queue").Queue()
    for wid in worker_ids:
        id_queue.put(wid)

    results = []
    jsonl_path = out_dir / f"{args.tier}_live.jsonl"

    def run_wrapped(job):
        wid = id_queue.get()
        try:
            res = run_single_trial(args.tier, wid, job, out_dir, snippet)
            with PRINT_LOCK:
                with open(jsonl_path, "a") as f:
                    f.write(json.dumps(res) + "\n")
            return res
        finally:
            id_queue.put(wid)

    with concurrent.futures.ThreadPoolExecutor(max_workers=safe_workers) as ex:
        futs = [ex.submit(run_wrapped, j) for j in jobs]
        for f in concurrent.futures.as_completed(futs):
            results.append(f.result())

    out_path.write_text(json.dumps({"tier": args.tier, "count": len(results), "results": results}, indent=2))
    print(f"=== Finished {args.tier}: {len(results)} trials saved to {out_path} ===", flush=True)


if __name__ == "__main__":
    main()
