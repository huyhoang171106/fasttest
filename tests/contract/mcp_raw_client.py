#!/usr/bin/env python3
"""Raw JSON-RPC conformance client for `fasttest mcp` (the second
MCP client beside Droid, VAL-MCP-019; ADR-002).

Usage:
    python3 tests/contract/mcp_raw_client.py [fixture_dir] [state_dir]

Spawns the built binary (`.igel/target/debug/fasttest`, falling
back to `target/debug/fasttest`) in `fixture_dir` and walks:
initialize (negotiation) -> tools/list (size + names) ->
run_tests (failing fixture, isError false) -> get_failures ->
allowlist rejection (command_not_allowed) -> protocol error.
Prints a normalized transcript; exit 0 iff every check passes.
"""

import json
import os
import subprocess
import sys


def bin_path() -> str:
    root = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
    for cand in (".igel/target/debug/fasttest", "target/debug/fasttest"):
        path = os.path.join(root, cand)
        if os.path.exists(path):
            return path
    raise SystemExit("fasttest binary not built; run `igl build` first")


class Raw:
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
        self.transcript = []

    def send(self, obj):
        line = json.dumps(obj)
        self.transcript.append(">> " + line)
        self.proc.stdin.write(line + "\n")
        self.proc.stdin.flush()

    def recv(self):
        line = self.proc.stdout.readline()
        if not line:
            raise SystemExit("server closed stdout unexpectedly")
        self.transcript.append("<< " + line.strip())
        self.last_line = line
        return json.loads(line), line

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
        self.proc.stdin.close()
        self.proc.wait(timeout=10)


def check(cond, message):
    print(("PASS " if cond else "FAIL ") + message)
    if not cond:
        raise SystemExit(1)


def main() -> int:
    here = os.path.dirname(os.path.abspath(__file__))
    cwd = sys.argv[1] if len(sys.argv) > 1 else here
    state = sys.argv[2] if len(sys.argv) > 2 else "/tmp/fasttest-mcp-raw-state"
    raw = Raw(cwd, state)
    try:
        init = raw.call(
            "initialize",
            {
                "protocolVersion": "2025-06-18",
                "clientInfo": {"name": "raw-conformance", "version": "0"},
            },
        )
        version = init["result"]["protocolVersion"]
        check(version == "2025-06-18", f"negotiated protocolVersion {version}")

        listed = raw.call("tools/list", {})
        raw_line = raw.last_line
        tools = [t["name"] for t in listed["result"]["tools"]]
        check(len(raw_line.encode()) <= 5120, f"tools/list {len(raw_line.encode())}B <= 5120B")
        check(
            sorted(tools)
            == [
                "cancel_run",
                "get_failure_detail",
                "get_failures",
                "get_run_status",
                "plan_tests",
                "read_raw",
                "rerun_failed",
                "run_tests",
                "test_history",
            ],
            f"exactly 9 tools: {sorted(tools)}",
        )

        plan = raw.tool("plan_tests", {})
        check(plan["structuredContent"]["command"] == "plan", "plan_tests envelope")

        # Failing run: isError must be false (exit 1 is a result).
        run = raw.tool("run_tests", {"runner": "pytest"})
        sc = run["structuredContent"]
        check(run["isError"] is False, "failing run isError=false")
        check(sc["status"]["phase"] == "done", "run completed")
        run_id = sc["run_id"]

        failures = raw.tool("get_failures", {"run_id": run_id})
        check(failures["structuredContent"]["command"] == "failures", "get_failures envelope")

        # Allowlist: hook flag rejected, nothing spawns.
        denied = raw.tool(
            "run_tests", {"runner": "pytest", "args": ["-p", "evil"]}
        )
        check(denied["isError"] is True, "denied call isError=true")
        check(
            denied["structuredContent"]["error"]["code"] == "command_not_allowed",
            "command_not_allowed code",
        )

        bogus = raw.call("tools/bogus", {})
        check(bogus["error"]["code"] == -32601, "unknown method -32601")
    finally:
        raw.close()
    print("\n--- transcript ---")
    print("\n".join(raw.transcript))
    return 0


if __name__ == "__main__":
    sys.exit(main())
