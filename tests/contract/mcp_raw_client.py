#!/usr/bin/env python3
"""Raw JSON-RPC conformance client for `fasttest mcp` (VAL-MCP-019; ADR-002).

Usage:
    python3 tests/contract/mcp_raw_client.py [--check-golden PATH] [--write-golden PATH] [fixture_dir] [state_dir]

Spawns the built binary (`.igel/target/debug/fasttest`, falling back to
`target/debug/fasttest`) against a self-contained temporary pytest fixture
and walks the full VAL-MCP-019 conformance matrix:
  1. initialize unsupported version (-32602) + negotiated initialize (2025-06-18)
  2. tools/list (<= 5120 B, exact 9 tools)
  3. plan_tests
  4. passing run_tests
  5. failing run_tests (isError=false, exit 1) + get_failures + get_failure_detail + read_raw
  6. detach + run_limit error while active + long-poll get_run_status to completion
  7. detach slow run + cancel_run + get_run_status (verdict=interrupted, exit 4)
  8. command_not_allowed error (-p evil)
  9. config_untrusted error (untrusted repo [suites.custom])
 10. unknown method protocol error (-32601)

Produces a byte-stable normalized JSON conformance transcript (modulo
run_id/timestamps/paths/byte counts) that can be verified against or written
to `tests/contract/mcp-conformance-raw.json`.
"""

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time

EXPECTED_TOOLS = [
    "cancel_run",
    "get_failure_detail",
    "get_failures",
    "get_run_status",
    "plan_tests",
    "read_raw",
    "rerun_failed",
    "run_tests",
    "test_history",
]

ULID_RE = re.compile(r"\b01[0-9A-HJKMNP-TV-Z]{24}\b")
REF_PREFIX_RE = re.compile(r"\b01[0-9A-HJKMNP-TV-Z]{10}:([0-9a-f]{12})\b")
DUR_RE = re.compile(r"\b\d+(?:\.\d+)?(?:ms|s)\b")


def bin_path() -> str:
    env_bin = os.environ.get("FASTTEST_BIN")
    if env_bin and os.path.exists(env_bin):
        return env_bin
    root = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
    for cand in (".blood/release/fasttest", ".blood/debug/fasttest", ".igel/target/debug/fasttest", "target/debug/fasttest"):
        path = os.path.join(root, cand)
        if os.path.exists(path):
            return path
    raise SystemExit("fasttest binary not built; run `blood build --release` first")


def create_fixture(root: str) -> None:
    os.makedirs(root, exist_ok=True)
    with open(os.path.join(root, "pyproject.toml"), "w", encoding="utf-8") as f:
        f.write('[project]\nname = "mcp-conformance"\nversion = "0.1.0"\n')
    with open(os.path.join(root, "fasttest.toml"), "w", encoding="utf-8") as f:
        f.write('[suites.custom]\nargv = ["pytest", "test_pass.py"]\n')
    with open(os.path.join(root, "test_pass.py"), "w", encoding="utf-8") as f:
        f.write("def test_ok():\n    assert 1 + 1 == 2\n")
    with open(os.path.join(root, "test_fail.py"), "w", encoding="utf-8") as f:
        f.write(
            "def test_broken():\n"
            "    print('conformance failure marker')\n"
            "    assert False, 'conformance assertion boom'\n"
        )
    with open(os.path.join(root, "test_slow.py"), "w", encoding="utf-8") as f:
        f.write(
            "import time\n\n"
            "def test_slow_pass():\n"
            "    time.sleep(1.5)\n"
            "    assert True\n"
        )
    with open(os.path.join(root, "test_cancel.py"), "w", encoding="utf-8") as f:
        f.write(
            "import pathlib, time\n\n"
            "def test_hang():\n"
            "    pathlib.Path('cancel_ready').write_text('1')\n"
            "    time.sleep(30)\n"
            "    assert True\n"
        )


def normalize_str(s: str, fixture_dir: str, state_dir: str) -> str:
    s = s.replace(fixture_dir, "<FIXTURE_DIR>").replace(state_dir, "<STATE_DIR>")
    s = REF_PREFIX_RE.sub(r"<RUN_ID_PREFIX>:\1", s)
    s = ULID_RE.sub("<RUN_ID>", s)
    s = DUR_RE.sub("<DUR>", s)
    return s


def normalize_value(val, fixture_dir: str, state_dir: str, key: str = ""):
    if isinstance(val, dict):
        out = {}
        for k in sorted(val.keys()):
            v = val[k]
            if k in ("duration_ms", "elapsed_ms"):
                out[k] = 0
            elif k in ("stdout_bytes", "stderr_bytes", "total_bytes", "returned_bytes", "next_offset"):
                out[k] = "<BYTES>"
            elif k == "len" and key == "raw_data":
                out[k] = "<BYTES>"
            elif k in ("content", "content_base64") and key == "raw_data":
                out[k] = "<RAW_CONTENT>"
            elif k == "data" and val.get("command") == "raw":
                out[k] = normalize_value(v, fixture_dir, state_dir, key="raw_data")
            elif k == "content" and isinstance(v, list):
                out[k] = [
                    {
                        "type": item.get("type"),
                        "text": normalize_str(item.get("text", ""), fixture_dir, state_dir)
                        if key != "raw_result"
                        else "<RAW_TEXT>",
                    }
                    for item in v
                ]
            else:
                out[k] = normalize_value(v, fixture_dir, state_dir, key=k)
        return out
    if isinstance(val, list):
        return [normalize_value(x, fixture_dir, state_dir, key=key) for x in val]
    if isinstance(val, str):
        return normalize_str(val, fixture_dir, state_dir)
    return val


class RawClient:
    def __init__(self, cwd: str, state: str):
        self.proc = subprocess.Popen(
            [bin_path(), "mcp", "--state-dir", state],
            cwd=cwd,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            text=True,
        )
        self.next_id = 1
        self.last_line = ""

    def send(self, obj):
        line = json.dumps(obj, separators=(",", ":"))
        self.proc.stdin.write(line + "\n")
        self.proc.stdin.flush()

    def recv(self):
        while True:
            line = self.proc.stdout.readline()
            if not line:
                raise SystemExit("server closed stdout unexpectedly")
            frame = json.loads(line)
            # Ignore async server notifications (e.g., notifications/progress)
            if "id" not in frame:
                continue
            self.last_line = line
            return frame, line

    def call(self, method, params):
        rid = self.next_id
        self.next_id += 1
        self.send({"jsonrpc": "2.0", "id": rid, "method": method, "params": params})
        frame, _ = self.recv()
        assert frame.get("id") == rid, frame
        return frame

    def tool(self, name, arguments):
        frame = self.call("tools/call", {"name": name, "arguments": arguments})
        assert "result" in frame, frame
        return frame["result"]

    def close(self):
        try:
            self.proc.stdin.close()
        except Exception:
            pass
        self.proc.wait(timeout=10)


def check(cond, message):
    print(("PASS " if cond else "FAIL ") + message)
    if not cond:
        raise SystemExit(1)


def run_suite(fixture_dir: str, state_dir: str) -> dict:
    steps = []
    client = RawClient(fixture_dir, state_dir)
    try:
        # 1a. Unsupported protocol version rejected (-32602).
        bad_init = client.call(
            "initialize",
            {
                "protocolVersion": "1999-01-01",
                "clientInfo": {"name": "raw-conformance", "version": "1"},
            },
        )
        check(
            bad_init.get("error", {}).get("code") == -32602,
            f"unsupported protocolVersion -> -32602 (got {bad_init.get('error')})",
        )
        steps.append(
            {
                "step": "initialize_unsupported_version",
                "error_code": bad_init["error"]["code"],
            }
        )

        # 1b. Supported protocol version negotiation.
        init = client.call(
            "initialize",
            {
                "protocolVersion": "2025-06-18",
                "clientInfo": {"name": "raw-conformance", "version": "1"},
            },
        )
        version = init["result"]["protocolVersion"]
        check(version == "2025-06-18", f"negotiated protocolVersion {version}")
        steps.append(
            {
                "step": "initialize",
                "protocolVersion": version,
                "serverInfo": init["result"]["serverInfo"],
            }
        )

        # 2. tools/list size + exact 9 tools.
        listed = client.call("tools/list", {})
        raw_line = client.last_line
        tools = sorted(t["name"] for t in listed["result"]["tools"])
        check(len(raw_line.encode()) <= 5120, f"tools/list {len(raw_line.encode())}B <= 5120B")
        check(tools == EXPECTED_TOOLS, f"exactly 9 tools: {tools}")
        steps.append({"step": "tools_list", "tools": tools})

        # 3. plan_tests.
        plan = client.tool("plan_tests", {})
        check(plan["isError"] is False, "plan_tests isError=false")
        check(plan["structuredContent"]["command"] == "plan", "plan_tests envelope")
        steps.append(
            {
                "step": "plan_tests",
                "isError": plan["isError"],
                "structuredContent": normalize_value(
                    plan["structuredContent"], fixture_dir, state_dir
                ),
            }
        )

        # 4. Passing run_tests.
        passed = client.tool("run_tests", {"runner": "pytest", "args": ["test_pass.py"]})
        psc = passed["structuredContent"]
        check(passed["isError"] is False, "passing run isError=false")
        check(psc["status"]["phase"] == "done", "passing run phase=done")
        check(psc["status"]["verdict"] == "passed", f"passing run verdict={psc['status']['verdict']}")
        check(psc["data"]["totals"]["passed"] == 1, "passing run totals.passed=1")
        steps.append(
            {
                "step": "run_tests_passing",
                "isError": passed["isError"],
                "structuredContent": normalize_value(psc, fixture_dir, state_dir),
            }
        )

        # 5. Failing run_tests + get_failures + get_failure_detail + read_raw.
        failed = client.tool("run_tests", {"runner": "pytest", "args": ["test_fail.py"]})
        fsc = failed["structuredContent"]
        check(failed["isError"] is False, "failing run isError=false")
        check(fsc["status"]["phase"] == "done", "failing run phase=done")
        check(fsc["status"]["verdict"] == "failed", f"failing run verdict={fsc['status']['verdict']}")
        check(fsc["status"]["exit_code"] == 1, "failing run exit_code=1")
        fail_run_id = fsc["run_id"]
        steps.append(
            {
                "step": "run_tests_failing",
                "isError": failed["isError"],
                "structuredContent": normalize_value(fsc, fixture_dir, state_dir),
            }
        )

        failures = client.tool("get_failures", {"run_id": fail_run_id})
        fail_sc = failures["structuredContent"]
        check(failures["isError"] is False, "get_failures isError=false")
        check(fail_sc["command"] == "failures", "get_failures envelope")
        group_ref = fail_sc["data"]["groups"][0]["ref"]
        steps.append(
            {
                "step": "get_failures",
                "isError": failures["isError"],
                "structuredContent": normalize_value(fail_sc, fixture_dir, state_dir),
            }
        )

        detail = client.tool("get_failure_detail", {"ref": group_ref})
        det_sc = detail["structuredContent"]
        check(detail["isError"] is False, "get_failure_detail isError=false")
        check(det_sc["command"] == "detail", "get_failure_detail envelope")
        steps.append(
            {
                "step": "get_failure_detail",
                "isError": detail["isError"],
                "structuredContent": normalize_value(det_sc, fixture_dir, state_dir),
            }
        )

        raw = client.tool(
            "read_raw", {"run_id": fail_run_id, "stream": "stdout", "len": 4096}
        )
        raw_sc = raw["structuredContent"]
        check(raw["isError"] is False, "read_raw isError=false")
        check(raw_sc["command"] == "raw", "read_raw envelope")
        check(
            "conformance failure marker" in raw_sc["data"]["content"],
            "read_raw contains failure marker",
        )
        steps.append(
            {
                "step": "read_raw",
                "isError": raw["isError"],
                "structuredContent": normalize_value(raw_sc, fixture_dir, state_dir),
            }
        )

        # 6. Detach + run_limit while active + long-poll get_run_status to completion.
        detached = client.tool(
            "run_tests",
            {"runner": "pytest", "args": ["test_slow.py"], "detach": True},
        )
        dsc = detached["structuredContent"]
        check(detached["isError"] is False, "detach run isError=false")
        check(dsc["status"]["phase"] == "running", "detach run phase=running")
        slow_run_id = dsc["run_id"]
        steps.append(
            {
                "step": "detach_start",
                "isError": detached["isError"],
                "structuredContent": normalize_value(dsc, fixture_dir, state_dir),
            }
        )

        limited = client.tool("run_tests", {"runner": "pytest", "args": ["test_pass.py"]})
        lsc = limited["structuredContent"]
        check(limited["isError"] is True, "run_limit isError=true")
        check(lsc["error"]["code"] == "run_limit", f"run_limit code={lsc['error']['code']}")
        steps.append(
            {
                "step": "error_run_limit",
                "isError": limited["isError"],
                "structuredContent": normalize_value(lsc, fixture_dir, state_dir),
            }
        )

        polled = client.tool("get_run_status", {"run_id": slow_run_id, "wait_s": 30})
        polled_sc = polled["structuredContent"]
        check(polled["isError"] is False, "long-poll get_run_status isError=false")
        check(polled_sc["status"]["phase"] == "done", "long-poll phase=done")
        check(polled_sc["status"]["verdict"] == "passed", "long-poll verdict=passed")
        steps.append(
            {
                "step": "detach_long_poll_done",
                "isError": polled["isError"],
                "structuredContent": normalize_value(polled_sc, fixture_dir, state_dir),
            }
        )

        # 7. cancel_run on a detached slow run.
        hang = client.tool(
            "run_tests",
            {"runner": "pytest", "args": ["test_cancel.py"], "detach": True},
        )
        hsc = hang["structuredContent"]
        check(hang["isError"] is False, "cancel target detach isError=false")
        check(hsc["status"]["phase"] == "running", "cancel target phase=running")
        cancel_run_id = hsc["run_id"]

        ready_path = os.path.join(fixture_dir, "cancel_ready")
        deadline = time.monotonic() + 10.0
        while not os.path.exists(ready_path) and time.monotonic() < deadline:
            time.sleep(0.05)
        check(os.path.exists(ready_path), "cancel target started running")
        cancelled = client.tool("cancel_run", {"run_id": cancel_run_id})
        check(
            cancelled["isError"] is False,
            f"cancel_run isError=false (got {cancelled.get('structuredContent')})",
        )
        steps.append(
            {
                "step": "cancel_run",
                "isError": cancelled["isError"],
                "structuredContent": normalize_value(
                    cancelled["structuredContent"], fixture_dir, state_dir
                ),
            }
        )

        after_cancel = client.tool("get_run_status", {"run_id": cancel_run_id, "wait_s": 15})
        ac_sc = after_cancel["structuredContent"]
        check(after_cancel["isError"] is False, "post-cancel get_run_status isError=false")
        check(ac_sc["status"]["phase"] == "done", "post-cancel phase=done")
        check(
            ac_sc["status"]["verdict"] == "interrupted",
            f"post-cancel verdict={ac_sc['status']['verdict']}",
        )
        check(ac_sc["status"]["exit_code"] == 4, f"post-cancel exit_code={ac_sc['status']['exit_code']}")
        steps.append(
            {
                "step": "cancel_run_done",
                "isError": after_cancel["isError"],
                "structuredContent": normalize_value(ac_sc, fixture_dir, state_dir),
            }
        )

        # 8. Error class: command_not_allowed.
        denied = client.tool("run_tests", {"runner": "pytest", "args": ["-p", "evil"]})
        check(denied["isError"] is True, "command_not_allowed isError=true")
        check(
            denied["structuredContent"]["error"]["code"] == "command_not_allowed",
            "command_not_allowed code",
        )
        steps.append(
            {
                "step": "error_command_not_allowed",
                "isError": denied["isError"],
                "structuredContent": normalize_value(
                    denied["structuredContent"], fixture_dir, state_dir
                ),
            }
        )

        # 9. Error class: config_untrusted.
        untrusted = client.tool("run_tests", {"suite": "custom"})
        check(untrusted["isError"] is True, "config_untrusted isError=true")
        check(
            untrusted["structuredContent"]["error"]["code"] == "config_untrusted",
            f"config_untrusted code={untrusted['structuredContent']['error']['code']}",
        )
        steps.append(
            {
                "step": "error_config_untrusted",
                "isError": untrusted["isError"],
                "structuredContent": normalize_value(
                    untrusted["structuredContent"], fixture_dir, state_dir
                ),
            }
        )

        # 10. Protocol error: unknown method (-32601).
        bogus = client.call("tools/bogus", {})
        check(bogus["error"]["code"] == -32601, "unknown method -32601")
        steps.append({"step": "error_unknown_method", "error_code": bogus["error"]["code"]})
    finally:
        client.close()

    return {"schema": "mcp-conformance-v1", "steps": steps}


def main() -> int:
    parser = argparse.ArgumentParser(description="Raw JSON-RPC MCP conformance client")
    parser.add_argument("--check-golden", help="Compare normalized transcript against golden JSON")
    parser.add_argument("--write-golden", help="Write normalized transcript to golden JSON")
    parser.add_argument("positional", nargs="*", help="Optional [fixture_dir] [state_dir]")
    args = parser.parse_args()

    tmp_root = tempfile.mkdtemp(prefix="fasttest-mcp-raw-")
    try:
        fixture_dir = os.path.join(tmp_root, "fixture")
        create_fixture(fixture_dir)
        state_dir = (
            args.positional[1]
            if len(args.positional) >= 2
            else os.path.join(tmp_root, "state")
        )
        transcript = run_suite(fixture_dir, state_dir)
        rendered = json.dumps(transcript, indent=2, sort_keys=True) + "\n"

        if args.write_golden:
            with open(args.write_golden, "w", encoding="utf-8") as f:
                f.write(rendered)
            print(f"WROTE {args.write_golden}")

        if args.check_golden:
            with open(args.check_golden, "r", encoding="utf-8") as f:
                expected = f.read()
            check(
                rendered == expected,
                f"normalized transcript matches golden {args.check_golden}",
            )
    finally:
        shutil.rmtree(tmp_root, ignore_errors=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
