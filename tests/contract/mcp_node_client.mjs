#!/usr/bin/env node
/**
 * Independent Node.js JSON-RPC conformance client for `fasttest mcp`
 * (second offline re-runnable MCP client alongside `mcp_raw_client.py`,
 * VAL-MCP-019; ADR-002).
 *
 * Usage:
 *   node tests/contract/mcp_node_client.mjs [--check-golden PATH] [--write-golden PATH]
 *
 * Walks the exact same VAL-MCP-019 conformance matrix as `mcp_raw_client.py`
 * against the built binary (`.igel/target/debug/fasttest`, falling back to
 * `target/debug/fasttest`) and emits/checks a byte-stable normalized JSON
 * transcript (`tests/contract/mcp-conformance-node.json`).
 */

import { spawn } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import readline from "node:readline";
import { fileURLToPath } from "node:url";

const EXPECTED_TOOLS = [
  "cancel_run",
  "get_failure_detail",
  "get_failures",
  "get_run_status",
  "plan_tests",
  "read_raw",
  "rerun_failed",
  "run_tests",
  "test_history",
];

const ULID_RE = /\b01[0-9A-HJKMNP-TV-Z]{24}\b/g;
const REF_PREFIX_RE = /\b01[0-9A-HJKMNP-TV-Z]{10}:([0-9a-f]{12})\b/g;
const DUR_RE = /\b\d+(?:\.\d+)?(?:ms|s)\b/g;

function binPath() {
  if (process.env.FASTTEST_BIN && fs.existsSync(process.env.FASTTEST_BIN)) {
    return process.env.FASTTEST_BIN;
  }
  const here = path.dirname(fileURLToPath(import.meta.url));
  const root = path.resolve(here, "../..");
  for (const rel of [".blood/release/fasttest", ".blood/debug/fasttest", ".igel/target/debug/fasttest", "target/debug/fasttest"]) {
    const p = path.join(root, rel);
    if (fs.existsSync(p)) return p;
  }
  console.error("fasttest binary not built; run `blood build --release` first");
  process.exit(1);
}

function createFixture(root) {
  fs.mkdirSync(root, { recursive: true });
  fs.writeFileSync(
    path.join(root, "pyproject.toml"),
    '[project]\nname = "mcp-conformance"\nversion = "0.1.0"\n'
  );
  fs.writeFileSync(
    path.join(root, "fasttest.toml"),
    '[suites.custom]\nargv = ["pytest", "test_pass.py"]\n'
  );
  fs.writeFileSync(
    path.join(root, "test_pass.py"),
    "def test_ok():\n    assert 1 + 1 == 2\n"
  );
  fs.writeFileSync(
    path.join(root, "test_fail.py"),
    "def test_broken():\n" +
      "    print('conformance failure marker')\n" +
      "    assert False, 'conformance assertion boom'\n"
  );
  fs.writeFileSync(
    path.join(root, "test_slow.py"),
    "import time\n\ndef test_slow_pass():\n    time.sleep(1.5)\n    assert True\n"
  );
  fs.writeFileSync(
    path.join(root, "test_cancel.py"),
    "import pathlib, time\n\n" +
      "def test_hang():\n" +
      "    pathlib.Path('cancel_ready').write_text('1')\n" +
      "    time.sleep(30)\n" +
      "    assert True\n"
  );
}

function normalizeStr(s, fixtureDir, stateDir) {
  return s
    .split(fixtureDir)
    .join("<FIXTURE_DIR>")
    .split(stateDir)
    .join("<STATE_DIR>")
    .replace(REF_PREFIX_RE, "<RUN_ID_PREFIX>:$1")
    .replace(ULID_RE, "<RUN_ID>")
    .replace(DUR_RE, "<DUR>");
}

function normalizeValue(val, fixtureDir, stateDir, key = "") {
  if (val && typeof val === "object" && !Array.isArray(val)) {
    const out = {};
    for (const k of Object.keys(val).sort()) {
      const v = val[k];
      if (k === "duration_ms" || k === "elapsed_ms") {
        out[k] = 0;
      } else if (
        k === "stdout_bytes" ||
        k === "stderr_bytes" ||
        k === "total_bytes" ||
        k === "returned_bytes" ||
        k === "next_offset"
      ) {
        out[k] = "<BYTES>";
      } else if (k === "len" && key === "raw_data") {
        out[k] = "<BYTES>";
      } else if ((k === "content" || k === "content_base64") && key === "raw_data") {
        out[k] = "<RAW_CONTENT>";
      } else if (k === "data" && val.command === "raw") {
        out[k] = normalizeValue(v, fixtureDir, stateDir, "raw_data");
      } else {
        out[k] = normalizeValue(v, fixtureDir, stateDir, k);
      }
    }
    return out;
  }
  if (Array.isArray(val)) {
    return val.map((x) => normalizeValue(x, fixtureDir, stateDir, key));
  }
  if (typeof val === "string") {
    return normalizeStr(val, fixtureDir, stateDir);
  }
  return val;
}

function stableStringify(obj) {
  const sortRec = (v) => {
    if (v && typeof v === "object" && !Array.isArray(v)) {
      const o = {};
      for (const k of Object.keys(v).sort()) o[k] = sortRec(v[k]);
      return o;
    }
    if (Array.isArray(v)) return v.map(sortRec);
    return v;
  };
  return JSON.stringify(sortRec(obj), null, 2) + "\n";
}

function check(cond, message) {
  console.log((cond ? "PASS " : "FAIL ") + message);
  if (!cond) process.exit(1);
}

class NodeMcpClient {
  constructor(cwd, stateDir) {
    this.proc = spawn(binPath(), ["mcp", "--state-dir", stateDir], {
      cwd,
      stdio: ["pipe", "pipe", "inherit"],
    });
    this.rl = readline.createInterface({ input: this.proc.stdout });
    this.iter = this.rl[Symbol.asyncIterator]();
    this.nextId = 1;
    this.lastLine = "";
  }

  async call(method, params) {
    const id = this.nextId++;
    const payload = JSON.stringify({ jsonrpc: "2.0", id, method, params });
    this.proc.stdin.write(payload + "\n");
    while (true) {
      const next = await this.iter.next();
      if (next.done) {
        throw new Error("server closed stdout unexpectedly");
      }
      const line = next.value;
      const frame = JSON.parse(line);
      if (!("id" in frame)) continue; // skip async progress notifications
      this.lastLine = line + "\n";
      if (frame.id !== id) {
        throw new Error(`id mismatch: expected ${id}, got ${frame.id}`);
      }
      return frame;
    }
  }

  async tool(name, args) {
    const frame = await this.call("tools/call", { name, arguments: args });
    if (!("result" in frame)) {
      throw new Error(`expected result frame: ${JSON.stringify(frame)}`);
    }
    return frame.result;
  }

  async close() {
    this.proc.stdin.end();
    this.rl.close();
    await new Promise((resolve) => this.proc.once("exit", resolve));
  }
}

async function runSuite(fixtureDir, stateDir) {
  const steps = [];
  const client = new NodeMcpClient(fixtureDir, stateDir);
  try {
    // 1a. Unsupported protocol version -> -32602.
    const badInit = await client.call("initialize", {
      protocolVersion: "1999-01-01",
      clientInfo: { name: "node-conformance", version: "1" },
    });
    check(
      badInit?.error?.code === -32602,
      `unsupported protocolVersion -> -32602 (got ${JSON.stringify(badInit.error)})`
    );
    steps.push({
      step: "initialize_unsupported_version",
      error_code: badInit.error.code,
    });

    // 1b. Supported protocol version negotiation.
    const init = await client.call("initialize", {
      protocolVersion: "2025-06-18",
      clientInfo: { name: "node-conformance", version: "1" },
    });
    const version = init.result.protocolVersion;
    check(version === "2025-06-18", `negotiated protocolVersion ${version}`);
    steps.push({
      step: "initialize",
      protocolVersion: version,
      serverInfo: init.result.serverInfo,
    });

    // 2. tools/list size + exact 9 tools.
    const listed = await client.call("tools/list", {});
    const byteLen = Buffer.byteLength(client.lastLine, "utf8");
    const tools = listed.result.tools.map((t) => t.name).sort();
    check(byteLen <= 5120, `tools/list ${byteLen}B <= 5120B`);
    check(
      JSON.stringify(tools) === JSON.stringify(EXPECTED_TOOLS),
      `exactly 9 tools: ${JSON.stringify(tools)}`
    );
    steps.push({ step: "tools_list", tools });

    // 3. plan_tests.
    const plan = await client.tool("plan_tests", {});
    check(plan.isError === false, "plan_tests isError=false");
    check(plan.structuredContent.command === "plan", "plan_tests envelope");
    steps.push({
      step: "plan_tests",
      isError: plan.isError,
      structuredContent: normalizeValue(plan.structuredContent, fixtureDir, stateDir),
    });

    // 4. Passing run_tests.
    const passed = await client.tool("run_tests", {
      runner: "pytest",
      args: ["test_pass.py"],
    });
    const psc = passed.structuredContent;
    check(passed.isError === false, "passing run isError=false");
    check(psc.status.phase === "done", "passing run phase=done");
    check(psc.status.verdict === "passed", `passing run verdict=${psc.status.verdict}`);
    check(psc.data.totals.passed === 1, "passing run totals.passed=1");
    steps.push({
      step: "run_tests_passing",
      isError: passed.isError,
      structuredContent: normalizeValue(psc, fixtureDir, stateDir),
    });

    // 5. Failing run_tests + get_failures + get_failure_detail + read_raw.
    const failed = await client.tool("run_tests", {
      runner: "pytest",
      args: ["test_fail.py"],
    });
    const fsc = failed.structuredContent;
    check(failed.isError === false, "failing run isError=false");
    check(fsc.status.phase === "done", "failing run phase=done");
    check(fsc.status.verdict === "failed", `failing run verdict=${fsc.status.verdict}`);
    check(fsc.status.exit_code === 1, "failing run exit_code=1");
    const failRunId = fsc.run_id;
    steps.push({
      step: "run_tests_failing",
      isError: failed.isError,
      structuredContent: normalizeValue(fsc, fixtureDir, stateDir),
    });

    const failures = await client.tool("get_failures", { run_id: failRunId });
    const failSc = failures.structuredContent;
    check(failures.isError === false, "get_failures isError=false");
    check(failSc.command === "failures", "get_failures envelope");
    const groupRef = failSc.data.groups[0].ref;
    steps.push({
      step: "get_failures",
      isError: failures.isError,
      structuredContent: normalizeValue(failSc, fixtureDir, stateDir),
    });

    const detail = await client.tool("get_failure_detail", { ref: groupRef });
    const detSc = detail.structuredContent;
    check(detail.isError === false, "get_failure_detail isError=false");
    check(detSc.command === "detail", "get_failure_detail envelope");
    steps.push({
      step: "get_failure_detail",
      isError: detail.isError,
      structuredContent: normalizeValue(detSc, fixtureDir, stateDir),
    });

    const raw = await client.tool("read_raw", {
      run_id: failRunId,
      stream: "stdout",
      len: 4096,
    });
    const rawSc = raw.structuredContent;
    check(raw.isError === false, "read_raw isError=false");
    check(rawSc.command === "raw", "read_raw envelope");
    check(
      rawSc.data.content.includes("conformance failure marker"),
      "read_raw contains failure marker"
    );
    steps.push({
      step: "read_raw",
      isError: raw.isError,
      structuredContent: normalizeValue(rawSc, fixtureDir, stateDir),
    });

    // 6. Detach + run_limit while active + long-poll get_run_status to completion.
    const detached = await client.tool("run_tests", {
      runner: "pytest",
      args: ["test_slow.py"],
      detach: true,
    });
    const dsc = detached.structuredContent;
    check(detached.isError === false, "detach run isError=false");
    check(dsc.status.phase === "running", "detach run phase=running");
    const slowRunId = dsc.run_id;
    steps.push({
      step: "detach_start",
      isError: detached.isError,
      structuredContent: normalizeValue(dsc, fixtureDir, stateDir),
    });

    const limited = await client.tool("run_tests", {
      runner: "pytest",
      args: ["test_pass.py"],
    });
    const lsc = limited.structuredContent;
    check(limited.isError === true, "run_limit isError=true");
    check(lsc.error.code === "run_limit", `run_limit code=${lsc.error.code}`);
    steps.push({
      step: "error_run_limit",
      isError: limited.isError,
      structuredContent: normalizeValue(lsc, fixtureDir, stateDir),
    });

    const polled = await client.tool("get_run_status", {
      run_id: slowRunId,
      wait_s: 30,
    });
    const polledSc = polled.structuredContent;
    check(polled.isError === false, "long-poll get_run_status isError=false");
    check(polledSc.status.phase === "done", "long-poll phase=done");
    check(polledSc.status.verdict === "passed", "long-poll verdict=passed");
    steps.push({
      step: "detach_long_poll_done",
      isError: polled.isError,
      structuredContent: normalizeValue(polledSc, fixtureDir, stateDir),
    });

    // 7. cancel_run on a detached slow run.
    const hang = await client.tool("run_tests", {
      runner: "pytest",
      args: ["test_cancel.py"],
      detach: true,
    });
    const hsc = hang.structuredContent;
    check(hang.isError === false, "cancel target detach isError=false");
    check(hsc.status.phase === "running", "cancel target phase=running");
    const cancelRunId = hsc.run_id;

    const readyPath = path.join(fixtureDir, "cancel_ready");
    const deadline = Date.now() + 10_000;
    while (!fs.existsSync(readyPath) && Date.now() < deadline) {
      await new Promise((r) => setTimeout(r, 50));
    }
    check(fs.existsSync(readyPath), "cancel target started running");
    const cancelled = await client.tool("cancel_run", { run_id: cancelRunId });
    check(
      cancelled.isError === false,
      `cancel_run isError=false (got ${JSON.stringify(cancelled.structuredContent)})`
    );
    steps.push({
      step: "cancel_run",
      isError: cancelled.isError,
      structuredContent: normalizeValue(
        cancelled.structuredContent,
        fixtureDir,
        stateDir
      ),
    });

    const afterCancel = await client.tool("get_run_status", {
      run_id: cancelRunId,
      wait_s: 15,
    });
    const acSc = afterCancel.structuredContent;
    check(afterCancel.isError === false, "post-cancel get_run_status isError=false");
    check(acSc.status.phase === "done", "post-cancel phase=done");
    check(
      acSc.status.verdict === "interrupted",
      `post-cancel verdict=${acSc.status.verdict}`
    );
    check(acSc.status.exit_code === 4, `post-cancel exit_code=${acSc.status.exit_code}`);
    steps.push({
      step: "cancel_run_done",
      isError: afterCancel.isError,
      structuredContent: normalizeValue(acSc, fixtureDir, stateDir),
    });

    // 8. Error class: command_not_allowed.
    const denied = await client.tool("run_tests", {
      runner: "pytest",
      args: ["-p", "evil"],
    });
    check(denied.isError === true, "command_not_allowed isError=true");
    check(
      denied.structuredContent.error.code === "command_not_allowed",
      "command_not_allowed code"
    );
    steps.push({
      step: "error_command_not_allowed",
      isError: denied.isError,
      structuredContent: normalizeValue(
        denied.structuredContent,
        fixtureDir,
        stateDir
      ),
    });

    // 9. Error class: config_untrusted.
    const untrusted = await client.tool("run_tests", { suite: "custom" });
    check(untrusted.isError === true, "config_untrusted isError=true");
    check(
      untrusted.structuredContent.error.code === "config_untrusted",
      `config_untrusted code=${untrusted.structuredContent.error.code}`
    );
    steps.push({
      step: "error_config_untrusted",
      isError: untrusted.isError,
      structuredContent: normalizeValue(
        untrusted.structuredContent,
        fixtureDir,
        stateDir
      ),
    });

    // 10. Protocol error: unknown method (-32601).
    const bogus = await client.call("tools/bogus", {});
    check(bogus?.error?.code === -32601, "unknown method -32601");
    steps.push({ step: "error_unknown_method", error_code: bogus.error.code });
  } finally {
    await client.close();
  }
  return { schema: "mcp-conformance-v1", steps };
}

async function main() {
  let checkGolden = null;
  let writeGolden = null;
  const argv = process.argv.slice(2);
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === "--check-golden") checkGolden = argv[++i];
    else if (argv[i] === "--write-golden") writeGolden = argv[++i];
  }

  const tmpBase = fs.existsSync(os.tmpdir()) ? os.tmpdir() : "/tmp";
  const tmpRoot = fs.mkdtempSync(path.join(tmpBase, "fasttest-mcp-node-"));
  try {
    const fixtureDir = path.join(tmpRoot, "fixture");
    const stateDir = path.join(tmpRoot, "state");
    createFixture(fixtureDir);
    const transcript = await runSuite(fixtureDir, stateDir);
    const rendered = stableStringify(transcript);

    if (writeGolden) {
      fs.writeFileSync(writeGolden, rendered, "utf8");
      console.log(`WROTE ${writeGolden}`);
    }
    if (checkGolden) {
      const expected = fs.readFileSync(checkGolden, "utf8");
      check(
        rendered === expected,
        `normalized transcript matches golden ${checkGolden}`
      );
    }
  } finally {
    fs.rmSync(tmpRoot, { recursive: true, force: true });
  }
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
