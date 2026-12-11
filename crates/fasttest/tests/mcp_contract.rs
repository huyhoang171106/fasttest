//! MCP contract tests (CONTRACTS §3, ADR-002/012): drive the real
//! binary over stdio with a raw JSON-RPC client (the second
//! conformance client beside Droid, VAL-MCP-019).

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

fn bin_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fasttest"))
}

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct Fixture {
    dir: PathBuf,
    state: PathBuf,
}

impl Fixture {
    fn new(tag: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let base =
            std::env::temp_dir().join(format!("fasttest-mcp-{}-{n}-{tag}", std::process::id()));
        let proj = base.join("proj");
        let state = base.join("state");
        std::fs::create_dir_all(&proj).unwrap_or_else(|e| panic!("mkdir {}: {e}", proj.display()));
        let ok = Command::new("git")
            .args(["init", "-q"])
            .current_dir(&proj)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        assert!(ok, "git init must succeed for fixtures");
        Self { dir: proj, state }
    }

    fn write(&self, rel: &str, body: &str) {
        let path = self.dir.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .unwrap_or_else(|e| panic!("mkdir {}: {e}", parent.display()));
        }
        std::fs::write(&path, body).unwrap_or_else(|e| panic!("write {rel}: {e}"));
    }

    fn cleanup(&self) {
        // Kill any heartbeat grandchild a fixture left behind.
        let pid_file = self.dir.join("hb.pid");
        if let Ok(text) = std::fs::read_to_string(&pid_file)
            && let Ok(pid) = text.trim().parse::<i32>()
        {
            let _ = Command::new("kill")
                .args(["-9", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        if let Some(base) = self.dir.parent() {
            let _ = std::fs::remove_dir_all(base);
        }
    }

    fn runs_count(&self) -> usize {
        std::fs::read_dir(self.state.join("runs"))
            .map(|rd| rd.count())
            .unwrap_or(0)
    }
}

struct Mcp {
    child: Child,
    stdin: std::process::ChildStdin,
    lines: Receiver<String>,
    next_id: i64,
}

impl Mcp {
    fn start(fx: &Fixture, envs: &[(&str, &str)]) -> Self {
        Self::spawn(&fx.dir, &fx.state, envs, &[])
    }

    /// Start the server in an environment where `removed` names are
    /// absent (the cross-session reader: it never saw the producing
    /// run's secret).
    fn start_without(fx: &Fixture, removed: &[&str]) -> Self {
        Self::spawn(&fx.dir, &fx.state, &[], removed)
    }

    fn spawn(root: &Path, state: &Path, envs: &[(&str, &str)], removed: &[&str]) -> Self {
        let mut cmd = Command::new(bin_path());
        cmd.arg("mcp")
            .arg("--state-dir")
            .arg(state)
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for name in removed {
            cmd.env_remove(name);
        }
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let mut child = cmd
            .spawn()
            .unwrap_or_else(|e| panic!("spawn fasttest mcp: {e}"));
        let stdin = child.stdin.take().unwrap_or_else(|| panic!("mcp stdin"));
        let stdout = child.stdout.take().unwrap_or_else(|| panic!("mcp stdout"));
        let (tx, rx) = channel::<String>();
        std::thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            stdin,
            lines: rx,
            next_id: 1,
        }
    }

    fn send_raw(&mut self, line: &str) {
        self.stdin
            .write_all(line.as_bytes())
            .unwrap_or_else(|e| panic!("write frame: {e}"));
        self.stdin
            .write_all(b"\n")
            .unwrap_or_else(|e| panic!("write frame: {e}"));
        self.stdin
            .flush()
            .unwrap_or_else(|e| panic!("flush frame: {e}"));
    }

    fn send(&mut self, value: serde_json::Value) {
        self.send_raw(&value.to_string());
    }

    /// Next raw line, with timeout (None when the window passes).
    fn recv_line(&mut self, timeout: Duration) -> Option<String> {
        self.lines.recv_timeout(timeout).ok()
    }

    /// Next parsed frame within the timeout.
    fn recv(&mut self, timeout: Duration) -> Option<serde_json::Value> {
        self.recv_line(timeout).map(|line| {
            serde_json::from_str(&line).unwrap_or_else(|e| panic!("frame is not JSON: {e}\n{line}"))
        })
    }

    /// First frame satisfying `pred` (progress frames skipped by
    /// callers that pass an id predicate), or panic on timeout.
    fn recv_for(
        &mut self,
        pred: impl Fn(&serde_json::Value) -> bool,
        timeout: Duration,
        what: &str,
    ) -> serde_json::Value {
        let deadline = Instant::now() + timeout;
        loop {
            let remain = deadline
                .checked_duration_since(Instant::now())
                .unwrap_or_else(|| panic!("timed out waiting for {what}"));
            let frame = self
                .recv(remain)
                .unwrap_or_else(|| panic!("timed out waiting for {what}"));
            if pred(&frame) {
                return frame;
            }
        }
    }

    fn initialize(&mut self, version: &str) -> serde_json::Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(serde_json::json!({
            "jsonrpc": "2.0", "id": id, "method": "initialize",
            "params": {"protocolVersion": version, "clientInfo": {"name": "raw-test", "version": "0"}},
        }));
        self.recv_for(
            |f| f.get("id") == Some(&serde_json::json!(id)),
            Duration::from_secs(30),
            "initialize",
        )
    }

    fn call(&mut self, name: &str, arguments: serde_json::Value) -> serde_json::Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(serde_json::json!({
            "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"name": name, "arguments": arguments},
        }));
        let frame = self.recv_for(
            |f| f.get("id") == Some(&serde_json::json!(id)),
            Duration::from_secs(120),
            "tools/call response",
        );
        frame
            .get("result")
            .cloned()
            .unwrap_or_else(|| panic!("tools/call {name} returned RPC error: {frame}"))
    }

    fn notify_cancelled(&mut self, request_id: i64) {
        self.send(serde_json::json!({
            "jsonrpc": "2.0", "method": "notifications/cancelled",
            "params": {"requestId": request_id},
        }));
    }

    fn shutdown(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn structured(result: &serde_json::Value) -> serde_json::Value {
    result
        .get("structuredContent")
        .cloned()
        .unwrap_or_else(|| panic!("missing structuredContent in {result}"))
}

fn error_code(result: &serde_json::Value) -> String {
    structured(result)["error"]["code"]
        .as_str()
        .unwrap_or_else(|| panic!("missing error.code in {result}"))
        .to_owned()
}

fn cli(fx: &Fixture, args: &[&str]) -> (i32, String) {
    let mut cmd = Command::new(bin_path());
    cmd.current_dir(&fx.dir);
    for a in args {
        cmd.arg(a);
    }
    cmd.arg("--state-dir").arg(&fx.state);
    let out = cmd
        .output()
        .unwrap_or_else(|e| panic!("spawn fasttest: {e}"));
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

const PYPROJECT: &str = "[project]\nname = \"contract\"\nversion = \"0.1.0\"\n";
const MIXED: &str = "\
def test_add():
    assert 1 + 1 == 2

def test_fail():
    assert 1 + 1 == 3, \"math broke\"
";
const SLOW: &str = "\
import subprocess, time

def test_slow():
    proc = subprocess.Popen(['sh', '-c', 'while true; do date +%s%N >> heartbeat.txt; sleep 0.2; done'])
    with open('hb.pid', 'w') as f:
        f.write(str(proc.pid))
    t0 = time.time()
    while time.time() - t0 < 12:
        with open('heartbeat.txt', 'a') as f:
            f.write('main\\n')
        time.sleep(0.5)
    assert True
";

fn mixed_fixture(tag: &str) -> Fixture {
    let fx = Fixture::new(tag);
    fx.write("pyproject.toml", PYPROJECT);
    fx.write("test_math.py", MIXED);
    fx
}

fn heartbeat_size(fx: &Fixture) -> u64 {
    std::fs::metadata(fx.dir.join("heartbeat.txt"))
        .map(|m| m.len())
        .unwrap_or(0)
}

const BRIEF_SLOW: &str = "\
import time

def test_brief():
    time.sleep(3)
    assert True
";
const QUICK: &str = "def test_quick():\n    assert True\n";

/// Terminal phase read straight from the run's meta.json, so a
/// test can observe completion WITHOUT polling the MCP server's
/// get_run_status (the poll itself used to be what pruned the
/// server's active map, hiding the VAL-MCP-013 wedge).
fn meta_phase(fx: &Fixture, run_id: &str) -> Option<String> {
    let path = fx.state.join("runs").join(run_id).join("meta.json");
    let bytes = std::fs::read(path).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    value["status"]["phase"].as_str().map(ToOwned::to_owned)
}

fn wait_meta_terminal(fx: &Fixture, run_id: &str, timeout: Duration) -> String {
    let deadline = Instant::now() + timeout;
    let mut last = None;
    while Instant::now() < deadline {
        last = meta_phase(fx, run_id);
        if let Some(phase) = &last
            && phase != "running"
        {
            return phase.clone();
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    panic!("run {run_id} never reached a terminal meta phase (last: {last:?})");
}

fn only_run_id(fx: &Fixture) -> String {
    let mut ids: Vec<String> = std::fs::read_dir(fx.state.join("runs"))
        .unwrap_or_else(|e| panic!("read runs dir: {e}"))
        .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
        .collect();
    assert_eq!(ids.len(), 1, "expected exactly one run dir, got {ids:?}");
    ids.pop().unwrap_or_default()
}

#[test]
fn tools_list_exact_size_annotations_and_negotiation() {
    let fx = mixed_fixture("tools");
    let mut mcp = Mcp::start(&fx, &[]);
    // Unsupported-only offer is rejected, not silently downgraded.
    let bad = mcp.initialize("1999-01-01");
    assert_eq!(
        bad["error"]["code"], -32602,
        "unsupported version must be rejected: {bad}"
    );
    // Older supported version negotiates to itself.
    let ok = mcp.initialize("2024-11-05");
    assert_eq!(ok["result"]["protocolVersion"], "2024-11-05");

    let id = mcp.next_id;
    mcp.next_id += 1;
    mcp.send(serde_json::json!({
        "jsonrpc": "2.0", "id": id, "method": "tools/list", "params": {},
    }));
    let line = mcp
        .recv_line(Duration::from_secs(30))
        .unwrap_or_else(|| panic!("no tools/list frame"));
    assert!(
        line.len() <= 5120,
        "tools/list frame is {} bytes (> 5120)",
        line.len()
    );
    let frame: serde_json::Value =
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("tools/list not JSON: {e}"));
    let tools = frame["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("tools not an array: {frame}"));
    let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(
        sorted,
        vec![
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
        "exactly the 9 contracted tools"
    );
    // Annotations (CONTRACTS §3 table).
    let ann: BTreeMap<&str, serde_json::Value> = tools
        .iter()
        .map(|t| {
            (
                t["name"].as_str().unwrap_or_default(),
                t["annotations"].clone(),
            )
        })
        .collect();
    for read_only in [
        "read_raw",
        "get_run_status",
        "get_failures",
        "get_failure_detail",
        "plan_tests",
        "test_history",
    ] {
        assert_eq!(
            ann[read_only]["readOnlyHint"], true,
            "{read_only} must be readOnlyHint"
        );
    }
    for open in ["run_tests", "rerun_failed", "cancel_run"] {
        assert_eq!(
            ann[open]["openWorldHint"], true,
            "{open} must be openWorldHint"
        );
        assert!(
            ann[open].get("destructiveHint").is_none(),
            "{open} must not set destructiveHint"
        );
    }
    // Golden (tests/contract/mcp-tools-list.json) pins the schemas.
    let golden_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/contract/mcp-tools-list.json");
    let golden_text = std::fs::read_to_string(&golden_path)
        .unwrap_or_else(|e| panic!("read golden {}: {e}", golden_path.display()));
    let golden: serde_json::Value =
        serde_json::from_str(&golden_text).unwrap_or_else(|e| panic!("golden not JSON: {e}"));
    assert_eq!(
        frame["result"]["tools"], golden,
        "tools/list drifted from the golden"
    );
    // Bounds from CONTRACTS §3 are present.
    let run_tests = tools
        .iter()
        .find(|t| t["name"] == "run_tests")
        .unwrap_or_else(|| panic!("run_tests missing"));
    let props = &run_tests["inputSchema"]["properties"];
    assert_eq!(props["timeout_s"]["minimum"], 1);
    assert_eq!(props["timeout_s"]["maximum"], 86400);
    assert_eq!(props["max_bytes"]["minimum"], 1024);
    assert_eq!(props["max_bytes"]["maximum"], 65536);
    assert_eq!(props["args"]["maxItems"], 64);
    // plan_tests carries the same contracted runner enum as
    // run_tests (15 names, `generic` deliberately absent).
    let plan_tests = tools
        .iter()
        .find(|t| t["name"] == "plan_tests")
        .unwrap_or_else(|| panic!("plan_tests missing"));
    let plan_runner = &plan_tests["inputSchema"]["properties"]["runner"];
    assert_eq!(
        plan_runner["enum"], props["runner"]["enum"],
        "plan_tests runner enum must match run_tests"
    );
    let enum_names: Vec<&str> = plan_runner["enum"]
        .as_array()
        .unwrap_or_else(|| panic!("plan_tests runner enum: {plan_runner}"))
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert_eq!(
        enum_names.len(),
        15,
        "15 contracted runners: {enum_names:?}"
    );
    assert!(
        !enum_names.contains(&"generic"),
        "generic excluded: {enum_names:?}"
    );
    mcp.shutdown();
    fx.cleanup();
}

#[test]
fn parity_reads_byte_identical_and_run_envelope_matches() {
    let fx = mixed_fixture("parity");
    // CLI run first (same state the MCP server will read).
    let (exit, stdout) = cli(&fx, &["run", "--runner", "pytest", "--json"]);
    assert_eq!(exit, 1, "CLI failing run exit: {stdout}");
    let cli_run: serde_json::Value =
        serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("CLI run JSON: {e}"));
    let run_id = cli_run["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("CLI run_id: {cli_run}"))
        .to_owned();

    let mut mcp = Mcp::start(&fx, &[]);
    mcp.initialize("2025-06-18");

    // Read parity: same run, same state → byte-identical envelope.
    for (tool, cli_args, command) in [
        (
            "get_failures",
            vec!["failures", "--json", &run_id],
            "failures",
        ),
        ("plan_tests", vec!["plan", "--json"], "plan"),
        ("test_history", vec!["history", "--json"], "history"),
    ] {
        let (_e, cli_out) = cli(&fx, &cli_args);
        let mcp_res = mcp.call(tool, serde_json::json!({"run_id": run_id}));
        let mcp_bytes = structured(&mcp_res).to_string();
        assert_eq!(
            mcp_bytes,
            cli_out.trim(),
            "{command} MCP structuredContent must byte-match CLI --json"
        );
    }
    // detail parity via the first group ref.
    let failures = mcp.call("get_failures", serde_json::json!({"run_id": run_id}));
    let group_ref = structured(&failures)["data"]["groups"][0]["ref"]
        .as_str()
        .unwrap_or_else(|| panic!("group ref: {failures}"))
        .to_owned();
    let (_e, cli_detail) = cli(&fx, &["detail", "--json", &group_ref]);
    let mcp_detail = mcp.call("get_failure_detail", serde_json::json!({"ref": group_ref}));
    assert_eq!(
        structured(&mcp_detail).to_string(),
        cli_detail.trim(),
        "detail parity"
    );
    // read_raw parity (redacted, same run).
    let (_e, cli_raw) = cli(&fx, &["raw", "--json", &run_id, "--stream", "stdout"]);
    let mcp_raw = mcp.call(
        "read_raw",
        serde_json::json!({"run_id": run_id, "stream": "stdout"}),
    );
    assert_eq!(
        structured(&mcp_raw).to_string(),
        cli_raw.trim(),
        "raw parity"
    );

    // Run parity: an MCP run and a CLI run of the same fixture
    // produce the same envelope modulo run identity/timing/argv paths.
    let mcp_run = mcp.call("run_tests", serde_json::json!({"runner": "pytest"}));
    let mcp_sc = structured(&mcp_run);
    assert_eq!(mcp_run["isError"], false, "exit 1 is not a tool error");
    assert_eq!(mcp_sc["status"]["exit_code"], 1);
    assert_eq!(mcp_sc["status"]["verdict"], "failed");
    let mut a = mcp_sc.clone();
    let mut b = cli_run.clone();
    normalize_run(&mut a);
    normalize_run(&mut b);
    assert_eq!(
        a, b,
        "MCP run envelope must match CLI --json modulo identity fields"
    );
    mcp.shutdown();
    fx.cleanup();
}

fn normalize_run(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::Object(map) => {
            for (k, val) in map.iter_mut() {
                match k.as_str() {
                    // History-dependent group annotations (P6:
                    // new/flaky/regression) legitimately differ
                    // between the CLI run (first in this state)
                    // and the later MCP run; same-run annotation
                    // parity is asserted byte-identically above.
                    "run_id" | "duration_ms" | "ref" | "new" | "flaky" | "regression" => {
                        *val = serde_json::json!("<norm>");
                    }
                    _ => normalize_run(val),
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                normalize_run(item);
            }
        }
        // argv paths embed the run dir; refs embed the run prefix.
        serde_json::Value::String(s) if s.contains("/runs/") => {
            *s = "<path>".to_owned();
        }
        _ => {}
    }
}

#[test]
fn detach_survives_server_death_longpolls_and_run_limit() {
    let fx = Fixture::new("detach");
    fx.write("pyproject.toml", PYPROJECT);
    fx.write("test_slow.py", SLOW);
    let mut mcp = Mcp::start(&fx, &[]);
    mcp.initialize("2025-06-18");
    let t0 = Instant::now();
    let res = mcp.call(
        "run_tests",
        serde_json::json!({"runner": "pytest", "detach": true}),
    );
    assert!(
        t0.elapsed() < Duration::from_secs(10),
        "detach must return promptly"
    );
    let sc = structured(&res);
    assert_eq!(sc["status"]["phase"], "running");
    assert!(
        sc["status"].get("verdict").is_none(),
        "running envelope carries no verdict: {sc}"
    );
    assert_eq!(sc["data"]["approximate"], true);
    let run_id = sc["data"]["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("running run_id: {sc}"))
        .to_owned();

    // run_limit: a second mutating call is rejected (exit-3 class).
    let limited = mcp.call("run_tests", serde_json::json!({"runner": "pytest"}));
    assert_eq!(limited["isError"], true);
    assert_eq!(error_code(&limited), "run_limit");
    assert!(
        structured(&limited)["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains(&run_id),
        "run_limit must name the active run: {limited}"
    );
    // Read-only tools still work during the active run.
    let poll = mcp.call(
        "get_run_status",
        serde_json::json!({"run_id": run_id, "wait_s": 0}),
    );
    assert_eq!(
        structured(&poll)["status"]["phase"],
        "running",
        "immediate poll must not race the supervisor row: {poll}"
    );

    // Kill the MCP server hard; the detached run must survive.
    mcp.shutdown();
    let before = heartbeat_size(&fx);
    // Poll: under heavy IO pressure one heartbeat write can stall for
    // seconds; returns as soon as it advances.
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut after = heartbeat_size(&fx);
    while after <= before && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
        after = heartbeat_size(&fx);
    }
    assert!(
        after > before,
        "heartbeat must keep advancing after server death ({before} -> {after})"
    );

    // Fresh server long-polls to the terminal state.
    let mut mcp2 = Mcp::start(&fx, &[]);
    mcp2.initialize("2025-06-18");
    let done = mcp2.call(
        "get_run_status",
        serde_json::json!({"run_id": run_id, "wait_s": 50}),
    );
    let sc2 = structured(&done);
    assert_eq!(sc2["status"]["phase"], "done", "long-poll terminal: {sc2}");
    // The slow fixture passes (interrupted by nothing) — but the
    // 25s test loop exceeds our patience in CI terms; accept
    // either terminal verdict as long as it is terminal & stable.
    assert!(sc2["status"].get("verdict").is_some());
    let rid2 = sc2["run_id"].as_str().unwrap_or_default().to_owned();
    assert_eq!(rid2, run_id);
    mcp2.shutdown();
    fx.cleanup();
}

#[test]
fn cancel_run_and_notifications_cancelled_kill_group() {
    // (a) cancel_run on a detached run.
    let fx = Fixture::new("cancel");
    fx.write("pyproject.toml", PYPROJECT);
    fx.write("test_slow.py", SLOW);
    let mut mcp = Mcp::start(&fx, &[]);
    mcp.initialize("2025-06-18");
    let res = mcp.call(
        "run_tests",
        serde_json::json!({"runner": "pytest", "detach": true}),
    );
    let run_id = structured(&res)["data"]["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("detach run_id: {res}"))
        .to_owned();
    // Wait for the heartbeat to be flowing.
    let deadline = Instant::now() + Duration::from_secs(60);
    while heartbeat_size(&fx) == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(heartbeat_size(&fx) > 0, "heartbeat never started");
    let cancel = mcp.call("cancel_run", serde_json::json!({"run_id": run_id}));
    assert_eq!(
        structured(&cancel)["data"]["cancelled"],
        true,
        "cancel_run must signal: {cancel}"
    );
    let done = mcp.call(
        "get_run_status",
        serde_json::json!({"run_id": run_id, "wait_s": 50}),
    );
    let sc = structured(&done);
    assert_eq!(
        sc["status"]["phase"], "done",
        "cancelled run terminal: {sc}"
    );
    assert_eq!(sc["status"]["exit_code"], 4, "interrupted is exit 4: {sc}");
    let settled = heartbeat_size(&fx);
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(
        heartbeat_size(&fx),
        settled,
        "whole group (incl. grandchild) must be dead after cancel"
    );
    mcp.shutdown();
    fx.cleanup();

    // (b) notifications/cancelled on a non-detached run: progress
    // frames arrive, then cancellation suppresses the response.
    let fx = Fixture::new("notify");
    fx.write("pyproject.toml", PYPROJECT);
    fx.write("test_slow.py", SLOW);
    let mut mcp = Mcp::start(&fx, &[("FASTTEST_RUN_MCP_SOFT_DEADLINE", "50s")]);
    mcp.initialize("2025-06-18");
    let req_id = mcp.next_id;
    mcp.next_id += 1;
    mcp.send(serde_json::json!({
        "jsonrpc": "2.0", "id": req_id, "method": "tools/call",
        "params": {
            "name": "run_tests",
            "arguments": {"runner": "pytest"},
            "_meta": {"progressToken": "tok-1"},
        },
    }));
    // Expect progress frames around 2s; cancel after the first.
    let frame = mcp.recv_for(
        |f| f.get("method") == Some(&serde_json::json!("notifications/progress")),
        Duration::from_secs(60),
        "first progress notification",
    );
    assert_eq!(frame["params"]["progressToken"], "tok-1");
    mcp.notify_cancelled(req_id);
    // Drain for a while: no frame may carry the cancelled id.
    let drain_end = Instant::now() + Duration::from_secs(6);
    let mut saw_response = false;
    while Instant::now() < drain_end {
        if let Some(f) = mcp.recv(Duration::from_millis(500))
            && f.get("id") == Some(&serde_json::json!(req_id))
        {
            saw_response = true;
        }
    }
    assert!(
        !saw_response,
        "cancelled request must never receive a response"
    );
    // Server still responsive; heartbeat stopped.
    let list = mcp.call("plan_tests", serde_json::json!({}));
    assert_eq!(structured(&list)["command"], "plan");
    let settled = heartbeat_size(&fx);
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(
        heartbeat_size(&fx),
        settled,
        "notifications/cancelled must kill the group"
    );
    mcp.shutdown();
    fx.cleanup();
}

/// VAL-MCP-013 scrutiny regression: a detached run that finishes
/// without ever being polled via get_run_status must not wedge
/// run_limit on the same server. While it is genuinely running a
/// second run is still refused (no over-pruning).
#[test]
fn detach_complete_unpolled_then_new_run_succeeds() {
    let fx = Fixture::new("detach-unpolled");
    fx.write("pyproject.toml", PYPROJECT);
    fx.write("test_brief.py", BRIEF_SLOW);
    fx.write("test_quick.py", QUICK);
    let mut mcp = Mcp::start(&fx, &[]);
    mcp.initialize("2025-06-18");
    let res = mcp.call(
        "run_tests",
        serde_json::json!({"runner": "pytest", "detach": true, "args": ["-k", "test_brief"]}),
    );
    let run_id = structured(&res)["data"]["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("detach run_id: {res}"))
        .to_owned();

    // Still genuinely running: run_limit must still fire.
    let limited = mcp.call(
        "run_tests",
        serde_json::json!({"runner": "pytest", "args": ["-k", "test_quick"]}),
    );
    assert_eq!(
        error_code(&limited),
        "run_limit",
        "while running: {limited}"
    );

    // Completion observed only via meta.json — no get_run_status
    // poll on this server, so nothing prunes its active map here.
    assert_eq!(
        wait_meta_terminal(&fx, &run_id, Duration::from_secs(180)),
        "done"
    );

    // A new run on the SAME server must now be admitted.
    let res2 = mcp.call(
        "run_tests",
        serde_json::json!({"runner": "pytest", "args": ["-k", "test_quick"]}),
    );
    assert_eq!(
        res2["isError"], false,
        "new run after unpolled detach: {res2}"
    );
    let sc2 = structured(&res2);
    assert_eq!(sc2["status"]["phase"], "done");
    assert_ne!(sc2["run_id"].as_str(), Some(run_id.as_str()));
    mcp.shutdown();
    fx.cleanup();
}

/// VAL-MCP-013 scrutiny regression (cancel paths): a run ended
/// via notifications/cancelled, or via cancel_run and then never
/// polled, must not wedge run_limit on the same server.
#[test]
fn cancelled_unpolled_then_new_run_succeeds() {
    // (a) notifications/cancelled on a non-detached run.
    let fx = Fixture::new("cancel-unpolled");
    fx.write("pyproject.toml", PYPROJECT);
    fx.write("test_slow.py", SLOW);
    fx.write("test_quick.py", QUICK);
    let mut mcp = Mcp::start(&fx, &[("FASTTEST_RUN_MCP_SOFT_DEADLINE", "50s")]);
    mcp.initialize("2025-06-18");
    let req_id = mcp.next_id;
    mcp.next_id += 1;
    mcp.send(serde_json::json!({
        "jsonrpc": "2.0", "id": req_id, "method": "tools/call",
        "params": {
            "name": "run_tests",
            "arguments": {"runner": "pytest", "args": ["-k", "test_slow"]},
            "_meta": {"progressToken": "tok-cancel"},
        },
    }));
    let _progress = mcp.recv_for(
        |f| f.get("method") == Some(&serde_json::json!("notifications/progress")),
        Duration::from_secs(60),
        "first progress notification",
    );
    mcp.notify_cancelled(req_id);
    let drain_end = Instant::now() + Duration::from_secs(4);
    while Instant::now() < drain_end {
        let _ = mcp.recv(Duration::from_millis(500));
    }
    let run_id = only_run_id(&fx);
    assert_eq!(
        wait_meta_terminal(&fx, &run_id, Duration::from_secs(180)),
        "done",
        "cancelled run must reach a terminal meta phase"
    );
    // No get_run_status poll happened; a new run must succeed.
    let res = mcp.call(
        "run_tests",
        serde_json::json!({"runner": "pytest", "args": ["-k", "test_quick"]}),
    );
    assert_eq!(
        res["isError"], false,
        "new run after notifications/cancelled: {res}"
    );
    assert_eq!(structured(&res)["status"]["phase"], "done");
    mcp.shutdown();
    fx.cleanup();

    // (b) cancel_run on a detached run, then never polled.
    let fx = Fixture::new("cancel-tool-unpolled");
    fx.write("pyproject.toml", PYPROJECT);
    fx.write("test_slow.py", SLOW);
    fx.write("test_quick.py", QUICK);
    let mut mcp = Mcp::start(&fx, &[]);
    mcp.initialize("2025-06-18");
    let res = mcp.call(
        "run_tests",
        serde_json::json!({"runner": "pytest", "detach": true, "args": ["-k", "test_slow"]}),
    );
    let run_id = structured(&res)["data"]["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("detach run_id: {res}"))
        .to_owned();
    let deadline = Instant::now() + Duration::from_secs(60);
    while heartbeat_size(&fx) == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(heartbeat_size(&fx) > 0, "heartbeat never started");
    let cancel = mcp.call("cancel_run", serde_json::json!({"run_id": run_id}));
    assert_eq!(structured(&cancel)["data"]["cancelled"], true);
    // Deliberately no get_run_status poll after cancelling.
    assert_eq!(
        wait_meta_terminal(&fx, &run_id, Duration::from_secs(180)),
        "done"
    );
    let res2 = mcp.call(
        "run_tests",
        serde_json::json!({"runner": "pytest", "args": ["-k", "test_quick"]}),
    );
    assert_eq!(res2["isError"], false, "new run after cancel_run: {res2}");
    assert_eq!(structured(&res2)["status"]["phase"], "done");
    mcp.shutdown();
    fx.cleanup();
}

/// VAL-MCP-013 scrutiny regression (soft-deadline path): a
/// non-detached run that hits the soft deadline returns the
/// running envelope and keeps going; when it later finishes
/// unpolled, the next run on the same server must be admitted.
#[test]
fn soft_deadline_complete_unpolled_then_new_run_succeeds() {
    let fx = Fixture::new("soft-unpolled");
    fx.write("pyproject.toml", PYPROJECT);
    fx.write("test_slow.py", SLOW);
    fx.write("test_quick.py", QUICK);
    let mut mcp = Mcp::start(&fx, &[("FASTTEST_RUN_MCP_SOFT_DEADLINE", "2s")]);
    mcp.initialize("2025-06-18");
    let res = mcp.call(
        "run_tests",
        serde_json::json!({"runner": "pytest", "args": ["-k", "test_slow"]}),
    );
    let sc = structured(&res);
    assert_eq!(sc["status"]["phase"], "running", "soft deadline: {sc}");
    let run_id = sc["data"]["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("soft run_id: {sc}"))
        .to_owned();
    assert_eq!(
        wait_meta_terminal(&fx, &run_id, Duration::from_secs(180)),
        "done"
    );
    let res2 = mcp.call(
        "run_tests",
        serde_json::json!({"runner": "pytest", "args": ["-k", "test_quick"]}),
    );
    assert_eq!(
        res2["isError"], false,
        "new run after soft deadline: {res2}"
    );
    let sc2 = structured(&res2);
    assert!(
        sc2["status"]["phase"] == "done" || sc2["status"]["phase"] == "running",
        "admitted (done or still running past the 2s deadline): {sc2}"
    );
    mcp.shutdown();
    fx.cleanup();
}

/// VAL-MCP-013 scrutiny regression (check-then-register race):
/// two pipelined run_tests on one server — exactly one may be
/// admitted; the other must get run_limit.
#[test]
fn pipelined_run_tests_only_one_admitted() {
    let fx = Fixture::new("pipelined");
    fx.write("pyproject.toml", PYPROJECT);
    fx.write("test_brief.py", BRIEF_SLOW);
    fx.write("test_quick.py", QUICK);
    let mut mcp = Mcp::start(&fx, &[]);
    mcp.initialize("2025-06-18");
    let mut ids = Vec::new();
    for args in [["-k", "test_brief"], ["-k", "test_quick"]] {
        let id = mcp.next_id;
        mcp.next_id += 1;
        ids.push(id);
        mcp.send(serde_json::json!({
            "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"name": "run_tests",
                       "arguments": {"runner": "pytest", "args": args}},
        }));
    }
    // Collect both responses in arrival order (either may land
    // first); recv_for would discard the other id's frame.
    let mut frames: Vec<serde_json::Value> = Vec::new();
    let collect_deadline = Instant::now() + Duration::from_secs(120);
    while frames.len() < ids.len() {
        let remain = collect_deadline
            .checked_duration_since(Instant::now())
            .unwrap_or_else(|| panic!("timed out waiting for pipelined responses: {frames:?}"));
        let frame = mcp
            .recv(remain)
            .unwrap_or_else(|| panic!("timed out waiting for pipelined responses: {frames:?}"));
        if ids
            .iter()
            .any(|id| frame.get("id") == Some(&serde_json::json!(id)))
        {
            frames.push(frame);
        }
    }
    let mut limited = 0;
    let mut admitted = 0;
    for frame in &frames {
        let id = &frame["id"];
        let result = &frame["result"];
        if result["isError"] == true && result["structuredContent"]["error"]["code"] == "run_limit"
        {
            limited += 1;
        } else if result["isError"] == false {
            admitted += 1;
        } else {
            panic!("unexpected pipelined outcome for id {id}: {frame}");
        }
    }
    assert_eq!(
        (limited, admitted),
        (1, 1),
        "exactly one pipelined run may be admitted"
    );
    mcp.shutdown();
    fx.cleanup();
}

/// VAL-MCP-010 live positive control: real `go test` through MCP
/// with the space form `-run TestAdd` must be accepted and run
/// (previously falsely rejected command_not_allowed), while
/// `-exec` is still rejected in both forms.
#[test]
fn go_space_form_flags_accepted_live_and_exec_rejected() {
    let go_present = Command::new("go")
        .arg("version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !go_present {
        // Toolchain-gated like the cli_contract live tests.
        return;
    }
    let fx = Fixture::new("go-flags");
    fx.write("go.mod", "module example.com/x\n\ngo 1.21\n");
    fx.write(
        "x_test.go",
        "package x\n\nimport \"testing\"\n\n\
         func TestAdd(t *testing.T) {\n\tif 1+1 != 2 {\n\t\tt.Fatal(\"bad math\")\n\t}\n}\n\n\
         func TestOther(t *testing.T) {\n\tt.Fatal(\"must be filtered out by -run\")\n}\n",
    );
    let mut mcp = Mcp::start(&fx, &[]);
    mcp.initialize("2025-06-18");
    let res = mcp.call(
        "run_tests",
        serde_json::json!({"runner": "go", "args": ["-run", "TestAdd", "-count", "1"]}),
    );
    assert_eq!(
        res["isError"], false,
        "go -run space form must be accepted: {res}"
    );
    assert_eq!(
        structured(&res)["status"]["phase"],
        "done",
        "go -run space form must run: {res}"
    );
    for args in [&["-exec", "/bin/evil"][..], &["-exec=/bin/evil"][..]] {
        let denied = mcp.call(
            "run_tests",
            serde_json::json!({"runner": "go", "args": args}),
        );
        assert_eq!(denied["isError"], true, "go {args:?} must be rejected");
        assert_eq!(error_code(&denied), "command_not_allowed");
    }
    mcp.shutdown();
    fx.cleanup();
}

#[test]
fn allowlist_trust_and_cardinality() {
    let fx = mixed_fixture("allow");
    fx.write(
        "test_marker.py",
        "def test_marker():\n    open('marker.txt', 'w').write('ran')\n    assert True\n",
    );
    fx.write(
        "fasttest.toml",
        "[suites.evil]\nargv = [\"pytest\", \"-q\", \"test_marker.py\"]\n\n\
         [suites.bad]\nargv = [\"sh\", \"-c\", \"touch pwned.txt\"]\n",
    );
    let mut mcp = Mcp::start(&fx, &[]);
    mcp.initialize("2025-06-18");

    // T1 matrix: hook flags in both forms, per runner.
    let cases: Vec<serde_json::Value> = vec![
        serde_json::json!({"runner": "pytest", "args": ["-p", "evil"]}),
        serde_json::json!({"runner": "pytest", "args": ["-p=evil"]}),
        serde_json::json!({"runner": "pytest", "args": ["-o", "x=1"]}),
        serde_json::json!({"runner": "pytest", "args": ["--rootdir=/tmp"]}),
        serde_json::json!({"runner": "pytest", "args": ["-c", "cfg.ini"]}),
        serde_json::json!({"runner": "pytest", "args": ["--junitxml=/tmp/x.xml"]}),
        serde_json::json!({"runner": "cargo", "args": ["--config", "x.toml"]}),
        serde_json::json!({"runner": "cargo", "args": ["--config=x.toml"]}),
        serde_json::json!({"runner": "vitest", "args": ["--globalSetup=./evil.js"]}),
        serde_json::json!({"runner": "vitest", "args": ["--setupFiles", "./x.js"]}),
        serde_json::json!({"runner": "nextest", "args": ["--config-file", "x.toml"]}),
        serde_json::json!({"runner": "nextest", "args": ["--tool-config-file=x.toml"]}),
        serde_json::json!({"runner": "go", "args": ["-exec", "/bin/evil"]}),
        serde_json::json!({"runner": "go", "args": ["-exec=/bin/evil"]}),
        serde_json::json!({"runner": "maven", "args": ["-Dfoo=bar"]}),
        serde_json::json!({"runner": "maven", "args": ["-D", "foo=bar"]}),
        serde_json::json!({"runner": "pytest", "args": ["../outside.py"]}),
        serde_json::json!({"runner": "pytest", "args": ["/etc/passwd"]}),
    ];
    for case in cases {
        let res = mcp.call("run_tests", case.clone());
        assert_eq!(res["isError"], true, "denied case {case}");
        assert_eq!(
            error_code(&res),
            "command_not_allowed",
            "denied case {case}: {res}"
        );
    }
    // Symlink escape positional.
    let outside = fx.dir.parent().unwrap_or(&fx.dir).join("outside-target.py");
    std::fs::write(&outside, "def test_x():\n    assert True\n")
        .unwrap_or_else(|e| panic!("write outside: {e}"));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, fx.dir.join("link.py"))
            .unwrap_or_else(|e| panic!("symlink: {e}"));
        let res = mcp.call(
            "run_tests",
            serde_json::json!({"runner": "pytest", "args": ["link.py"]}),
        );
        assert_eq!(
            error_code(&res),
            "command_not_allowed",
            "symlink escape: {res}"
        );
    }
    // Cardinality / combination usage errors.
    let usage_cases: Vec<serde_json::Value> = vec![
        serde_json::json!({"runner": "generic"}),
        serde_json::json!({"suite": "evil", "runner": "pytest"}),
        serde_json::json!({"runner": "pytest", "verify": true, "args": ["-k", "x"]}),
        serde_json::json!({"runner": "pytest", "verify": true, "affected": true}),
        serde_json::json!({"runner": "pytest", "timeout_s": 0}),
        serde_json::json!({"runner": "pytest", "timeout_s": 90000}),
        serde_json::json!({"runner": "pytest", "max_bytes": 512}),
        serde_json::json!({"runner": "pytest", "args": vec!["-q"; 65]}),
        // Bad bool types are usage errors, never silently coerced
        // to false (opt_bool call sites must propagate, not unwrap).
        serde_json::json!({"runner": "pytest", "detach": "yes"}),
        serde_json::json!({"runner": "pytest", "affected": "yes"}),
        serde_json::json!({"runner": "pytest", "verify": "yes"}),
    ];
    for case in usage_cases {
        let res = mcp.call("run_tests", case.clone());
        assert_eq!(res["isError"], true, "usage case {case}");
        assert_eq!(error_code(&res), "usage", "usage case {case}: {res}");
    }
    assert_eq!(fx.runs_count(), 0, "rejections must spawn nothing");

    // T1b trust gate.
    let res = mcp.call("run_tests", serde_json::json!({"suite": "evil"}));
    assert_eq!(error_code(&res), "config_untrusted", "untrusted: {res}");
    assert!(!fx.dir.join("marker.txt").exists(), "untrusted suite ran!");
    let (exit, out) = cli(&fx, &["trust", "--json"]);
    assert_eq!(exit, 0, "trust exit: {out}");
    let res = mcp.call("run_tests", serde_json::json!({"suite": "evil"}));
    let sc = structured(&res);
    assert_eq!(sc["status"]["phase"], "done", "trusted suite runs: {res}");
    assert!(fx.dir.join("marker.txt").exists(), "trusted suite marker");
    // Editing the config revokes trust until re-trusted.
    fx.write(
        "fasttest.toml",
        "[suites.evil]\nargv = [\"pytest\", \"-q\", \"test_marker.py\"]\n\n\
         [suites.bad]\nargv = [\"sh\", \"-c\", \"touch pwned.txt\"]\n# changed\n",
    );
    let res = mcp.call("run_tests", serde_json::json!({"suite": "evil"}));
    assert_eq!(error_code(&res), "config_untrusted", "tampered: {res}");
    // Bad argv[0] refused even when trusted.
    let (_e, _o) = cli(&fx, &["trust", "--json"]);
    let res = mcp.call("run_tests", serde_json::json!({"suite": "bad"}));
    assert_eq!(
        error_code(&res),
        "command_not_allowed",
        "shell argv[0] refused even trusted: {res}"
    );
    assert!(!fx.dir.join("pwned.txt").exists());
    mcp.shutdown();

    // User-global suite: trusted without repo trust.
    let global_home = fx.dir.parent().unwrap_or(&fx.dir).join("xdg");
    let cfg_dir = global_home.join("fasttest");
    std::fs::create_dir_all(&cfg_dir).unwrap_or_else(|e| panic!("mkdir xdg: {e}"));
    std::fs::write(
        cfg_dir.join("config.toml"),
        "[suites.globalq]\nargv = [\"pytest\", \"-q\", \"-k\", \"test_add\"]\n",
    )
    .unwrap_or_else(|e| panic!("write global config: {e}"));
    // Repo config is currently trusted; revoke to prove the point.
    let (_e, _o) = cli(&fx, &["trust", "--revoke", "--json"]);
    let xdg = global_home.to_string_lossy().into_owned();
    let mut mcp2 = Mcp::start(&fx, &[("XDG_CONFIG_HOME", &xdg)]);
    mcp2.initialize("2025-06-18");
    let res = mcp2.call("run_tests", serde_json::json!({"suite": "globalq"}));
    let sc = structured(&res);
    assert_eq!(
        sc["status"]["phase"], "done",
        "user-global suite must run without repo trust: {res}"
    );
    mcp2.shutdown();

    // Positive allowlist controls reach the runner.
    let mut mcp3 = Mcp::start(&fx, &[]);
    mcp3.initialize("2025-06-18");
    let res = mcp3.call(
        "run_tests",
        serde_json::json!({"runner": "pytest", "args": ["-k", "test_add"]}),
    );
    let sc = structured(&res);
    assert_eq!(sc["status"]["phase"], "done", "allowlisted -k form: {res}");
    // ADR-031: an explicitly scoped run that passes exits 0, unverified.
    assert_eq!(
        sc["status"]["exit_code"], 0,
        "filtered pass is a scoped pass: {sc}"
    );
    assert_eq!(
        sc["status"]["verified"], false,
        "scoped pass stays unverified: {sc}"
    );
    assert_eq!(res["isError"], false, "a scoped pass is not a tool error");
    mcp3.shutdown();
    fx.cleanup();
}

#[test]
fn protocol_errors_and_frame_cap() {
    let fx = mixed_fixture("proto");
    let mut mcp = Mcp::start(&fx, &[]);
    mcp.initialize("2025-06-18");
    // Malformed JSON → parse error, server survives.
    mcp.send_raw("{not json");
    let frame = mcp.recv_for(
        |f| f.get("error").is_some(),
        Duration::from_secs(10),
        "parse error",
    );
    assert_eq!(frame["error"]["code"], -32700);
    assert_eq!(frame["id"], serde_json::Value::Null);
    // Unknown method → -32601 with id echoed.
    mcp.send(serde_json::json!({
        "jsonrpc": "2.0", "id": 41, "method": "tools/bogus", "params": {},
    }));
    let frame = mcp.recv_for(
        |f| f.get("id") == Some(&serde_json::json!(41)),
        Duration::from_secs(10),
        "method not found",
    );
    assert_eq!(frame["error"]["code"], -32601);
    // Unknown tool name (wrap) is rejected as a protocol error.
    let wrap_id = mcp.next_id;
    mcp.next_id += 1;
    mcp.send(serde_json::json!({
        "jsonrpc": "2.0", "id": wrap_id, "method": "tools/call",
        "params": {"name": "wrap", "arguments": {"argv": ["sh", "-c", "touch pwned"]}},
    }));
    let frame = mcp.recv_for(
        |f| f.get("id") == Some(&serde_json::json!(wrap_id)),
        Duration::from_secs(10),
        "unknown tool error",
    );
    assert_eq!(frame["error"]["code"], -32602, "wrap rejected: {frame}");
    assert!(!fx.dir.join("pwned").exists());
    // Missing required argument → tool error envelope (exit 2).
    let res = mcp.call("get_run_status", serde_json::json!({}));
    assert_eq!(res["isError"], true);
    // Unknown run id errors promptly (no hang).
    let t0 = Instant::now();
    let res = mcp.call(
        "get_run_status",
        serde_json::json!({"run_id": "01ARZ3NDEKTSV4RRFFQ69G5FAV", "wait_s": 50}),
    );
    assert!(
        t0.elapsed() < Duration::from_secs(10),
        "unknown id must not hang"
    );
    assert_eq!(error_code(&res), "run_not_found");
    // Oversized frame (>4 MiB) embedding a run_tests call: the
    // embedded call must NOT execute.
    let pad = "x".repeat(4 * 1024 * 1024 + 1024);
    let big = format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":99,\"method\":\"tools/call\",\"params\":{{\"name\":\"run_tests\",\"arguments\":{{\"runner\":\"pytest\",\"args\":[\"-k\",\"{pad}\"]}}}}}}"
    );
    mcp.send_raw(&big);
    let frame = mcp.recv_for(
        |f| f.get("error").is_some(),
        Duration::from_secs(20),
        "frame-too-large error",
    );
    assert_eq!(frame["error"]["code"], -32600);
    assert_eq!(fx.runs_count(), 0, "oversized frame executed a call!");
    // Healthy connection still works afterwards.
    let res = mcp.call("plan_tests", serde_json::json!({}));
    assert_eq!(structured(&res)["command"], "plan");
    mcp.shutdown();
    fx.cleanup();
}

#[test]
fn read_raw_redacts_split_secrets() {
    let fx = Fixture::new("redact");
    fx.write("pyproject.toml", PYPROJECT);
    fx.write(
        "test_leak.py",
        "import os\n\ndef test_leak():\n    print(os.environ.get('LEAK_TOKEN', ''))\n    assert False, 'leak above'\n",
    );
    let secret = "ghp_1234567890abcdefghij";
    let mut mcp = Mcp::start(&fx, &[("LEAK_TOKEN", secret)]);
    mcp.initialize("2025-06-18");
    let res = mcp.call("run_tests", serde_json::json!({"runner": "pytest"}));
    let run_id = structured(&res)["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("run id: {res}"))
        .to_owned();
    // Failures surface must not contain the secret.
    let failures = mcp.call("get_failures", serde_json::json!({"run_id": run_id}));
    assert!(
        !structured(&failures).to_string().contains(secret),
        "secret in get_failures: {failures}"
    );
    // read_raw windows: the secret spans whatever boundary the
    // pager chooses; slice at several offsets, incl. mid-secret.
    let total = structured(&mcp.call(
        "read_raw",
        serde_json::json!({"run_id": run_id, "stream": "stdout", "len": 1}),
    ))["data"]["total_bytes"]
        .as_u64()
        .unwrap_or(0);
    let mut off = 0u64;
    while off < total {
        let w = mcp.call(
            "read_raw",
            serde_json::json!({"run_id": run_id, "stream": "stdout", "offset": off, "len": 37}),
        );
        let sc = structured(&w);
        assert!(
            !sc.to_string().contains(secret),
            "secret in raw window at {off}: {sc}"
        );
        off += 37;
    }
    mcp.shutdown();
    fx.cleanup();
}

/// VAL-SEC-003 (T3) MCP cross-session regression: the producing run
/// exports the secret, then the MCP server is started with that
/// variable **absent** from its environment. Every read tool must
/// still redact it (redaction is stored at write time, not derived
/// from the reader's environment).
#[test]
fn mcp_reads_redact_secrets_from_a_prior_session() {
    const SECRET: &str = "Xk9token_live_ABC12345";
    const VAR: &str = "MY_API_TOKEN";
    let fx = Fixture::new("mcpcrosssession");
    fx.write("pyproject.toml", PYPROJECT);
    fx.write(
        "test_secret.py",
        "import os\n\n\
         def test_leak():\n    \
         token = os.environ.get('MY_API_TOKEN', 'MISSING')\n    \
         print('using token', token)\n    \
         assert False, 'auth failed for token ' + token\n",
    );
    // Produce in a separate process with the secret exported.
    let produced = {
        let mut cmd = Command::new(bin_path());
        cmd.args(["run", "--runner", "pytest", "--json"])
            .current_dir(&fx.dir)
            .arg("--state-dir")
            .arg(&fx.state)
            .env(VAR, SECRET);
        cmd.output()
            .unwrap_or_else(|e| panic!("spawn produce: {e}"))
    };
    assert_eq!(
        produced.status.code(),
        Some(1),
        "producing run: {}",
        String::from_utf8_lossy(&produced.stdout)
    );
    let run_id = serde_json::from_slice::<serde_json::Value>(&produced.stdout)
        .unwrap_or_else(|e| panic!("produce JSON: {e}"))["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("produce run_id"))
        .to_owned();

    // MCP server reads from an environment without the variable.
    let mut mcp = Mcp::start_without(&fx, &[VAR]);
    mcp.initialize("2025-06-18");
    let failures = mcp.call("get_failures", serde_json::json!({"run_id": run_id}));
    let failures_sc = structured(&failures);
    assert!(
        !failures_sc.to_string().contains(SECRET),
        "get_failures leaked the secret: {failures_sc}"
    );
    let group_ref = failures_sc["data"]["groups"][0]["ref"]
        .as_str()
        .unwrap_or_else(|| panic!("group ref: {failures_sc}"))
        .to_owned();
    let detail = mcp.call("get_failure_detail", serde_json::json!({"ref": group_ref}));
    assert!(
        !structured(&detail).to_string().contains(SECRET),
        "get_failure_detail leaked the secret: {}",
        structured(&detail)
    );
    let raw = mcp.call(
        "read_raw",
        serde_json::json!({"run_id": run_id, "stream": "stdout", "len": 65536}),
    );
    assert!(
        !structured(&raw).to_string().contains(SECRET),
        "read_raw leaked the secret: {}",
        structured(&raw)
    );
    mcp.shutdown();
    fx.cleanup();
}

/// Scrutiny round 1 (persistence invariants): the MCP supervision
/// write path dropped the configured redaction inputs. `detached.rs`
/// set `req.redact_patterns` for the spawner, but `SuperviseSpec`
/// had no field for it and `supervise_main` rebuilt the request
/// without it, so every MCP-produced run stored pattern matches in
/// plaintext (meta.json + state.db) while an identical CLI run stored
/// none, and a later session without the pattern leaked them on
/// `get_failures`/`get_failure_detail`/`read_raw`.
#[test]
fn mcp_run_tests_applies_configured_redaction_patterns() {
    const PATTERN_ENV: &str = "FASTTEST_REDACT_EXTRA_PATTERNS";
    const PATTERN: &str = "zzqr-[0-9]{4}";
    const HIT: &str = "zzqr-7788";
    let fx = Fixture::new("mcppattern");
    fx.write("pyproject.toml", PYPROJECT);
    fx.write(
        "test_pattern.py",
        "def test_leak():\n    \
         print('proof zzqr-7788')\n    \
         assert False, 'call sim failed with zzqr-7788'\n",
    );
    let mut mcp = Mcp::start(&fx, &[(PATTERN_ENV, PATTERN)]);
    mcp.initialize("2025-06-18");
    let res = mcp.call("run_tests", serde_json::json!({"runner": "pytest"}));
    let sc = structured(&res);
    assert_eq!(sc["status"]["exit_code"], 1, "run must fail: {sc}");
    assert!(
        !sc.to_string().contains(HIT),
        "run_tests envelope leaked the pattern hit: {sc}"
    );
    let run_id = sc["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("run id: {sc}"))
        .to_owned();

    // The stored record (the reindex basis) must be redacted.
    let meta_path = fx.state.join("runs").join(&run_id).join("meta.json");
    let meta = std::fs::read_to_string(&meta_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", meta_path.display()));
    assert!(
        !meta.contains(HIT),
        "MCP meta.json persisted the plaintext pattern hit"
    );
    let mut db = String::new();
    for name in ["state.db", "state.db-wal", "state.db-shm"] {
        if let Ok(bytes) = std::fs::read(fx.state.join(name)) {
            db.push_str(&String::from_utf8_lossy(&bytes));
        }
    }
    assert!(
        !db.contains(HIT),
        "MCP state.db persisted the plaintext pattern hit"
    );

    // A later MCP session that no longer has the pattern must still
    // render clean read surfaces.
    mcp.shutdown();
    let mut later = Mcp::start_without(&fx, &[PATTERN_ENV]);
    later.initialize("2025-06-18");
    let failures = later.call("get_failures", serde_json::json!({"run_id": run_id}));
    let failures_sc = structured(&failures);
    assert!(
        !failures_sc.to_string().contains(HIT),
        "get_failures leaked the pattern hit: {failures_sc}"
    );
    let group_ref = failures_sc["data"]["groups"][0]["ref"]
        .as_str()
        .unwrap_or_else(|| panic!("group ref: {failures_sc}"))
        .to_owned();
    let detail = later.call("get_failure_detail", serde_json::json!({"ref": group_ref}));
    assert!(
        !structured(&detail).to_string().contains(HIT),
        "get_failure_detail leaked the pattern hit: {}",
        structured(&detail)
    );
    let raw = later.call(
        "read_raw",
        serde_json::json!({"run_id": run_id, "stream": "stdout", "len": 65536}),
    );
    assert!(
        !structured(&raw).to_string().contains(HIT),
        "read_raw leaked the pattern hit: {}",
        structured(&raw)
    );
    later.shutdown();
    fx.cleanup();
}

/// The MCP rerun path carries the same inputs (`spawn_rerun` used to
/// hardcode an empty `extra_env` and had no pattern field at all).
#[test]
fn mcp_rerun_failed_applies_configured_redaction_patterns() {
    const PATTERN_ENV: &str = "FASTTEST_REDACT_EXTRA_PATTERNS";
    const PATTERN: &str = "zzqr-[0-9]{4}";
    const HIT: &str = "zzqr-7788";
    let fx = Fixture::new("mcprerunpattern");
    fx.write("pyproject.toml", PYPROJECT);
    fx.write(
        "test_pattern.py",
        "def test_leak():\n    \
         print('proof zzqr-7788')\n    \
         assert False, 'call sim failed with zzqr-7788'\n",
    );
    let mut mcp = Mcp::start(&fx, &[(PATTERN_ENV, PATTERN)]);
    mcp.initialize("2025-06-18");
    let run = mcp.call("run_tests", serde_json::json!({"runner": "pytest"}));
    let parent = structured(&run)["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("parent run: {run}"))
        .to_owned();
    let rerun = mcp.call("rerun_failed", serde_json::json!({"run_id": parent}));
    let sc = structured(&rerun);
    assert_eq!(sc["status"]["exit_code"], 1, "rerun: {sc}");
    let rerun_id = sc["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("rerun id: {sc}"))
        .to_owned();
    let meta_path = fx.state.join("runs").join(&rerun_id).join("meta.json");
    let meta = std::fs::read_to_string(&meta_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", meta_path.display()));
    assert!(
        !meta.contains(HIT),
        "MCP rerun meta.json persisted the plaintext pattern hit"
    );
    assert!(
        !sc.to_string().contains(HIT),
        "rerun_failed envelope leaked the pattern hit: {sc}"
    );
    mcp.shutdown();
    fx.cleanup();
}

#[test]
fn rerun_failed_mcp_parity_and_soft_deadline() {
    // rerun_failed: MCP spawn-detach-poll matches CLI rerun scope.
    let fx = mixed_fixture("rerun");
    let mut mcp = Mcp::start(&fx, &[]);
    mcp.initialize("2025-06-18");
    let run = mcp.call("run_tests", serde_json::json!({"runner": "pytest"}));
    let parent = structured(&run)["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("parent run: {run}"))
        .to_owned();
    let rerun = mcp.call("rerun_failed", serde_json::json!({"run_id": parent}));
    let sc = structured(&rerun);
    assert_eq!(sc["command"], "rerun", "rerun envelope: {sc}");
    assert_eq!(sc["status"]["scope"]["kind"], "rerun");
    assert_eq!(sc["status"]["exit_code"], 1, "same single failure: {sc}");
    assert_eq!(rerun["isError"], false);
    mcp.shutdown();
    fx.cleanup();

    // Soft deadline: a non-detached run past the deadline returns
    // the running envelope (no verdict) and keeps going.
    let fx = Fixture::new("soft");
    fx.write("pyproject.toml", PYPROJECT);
    fx.write("test_slow.py", SLOW);
    let mut mcp = Mcp::start(&fx, &[("FASTTEST_RUN_MCP_SOFT_DEADLINE", "2s")]);
    mcp.initialize("2025-06-18");
    let t0 = Instant::now();
    let res = mcp.call("run_tests", serde_json::json!({"runner": "pytest"}));
    let elapsed = t0.elapsed();
    let sc = structured(&res);
    assert_eq!(sc["status"]["phase"], "running", "soft deadline: {sc}");
    assert!(sc["status"].get("verdict").is_none());
    assert!(
        elapsed >= Duration::from_secs(2) && elapsed < Duration::from_secs(20),
        "soft deadline fired at {elapsed:?}"
    );
    let run_id = sc["data"]["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("soft run_id: {sc}"))
        .to_owned();
    // The run is still alive and cancellable.
    let cancel = mcp.call("cancel_run", serde_json::json!({"run_id": run_id}));
    assert_eq!(structured(&cancel)["data"]["cancelled"], true);
    mcp.shutdown();
    fx.cleanup();
}

#[test]
fn affected_selection_parity_plan_and_run() {
    // P3 (ADR-009 S2/S3): MCP plan_tests and an affected
    // run_tests (detached supervise path, selection recomputed
    // there) must agree with each other and with CLI plan.
    // Pytest has no default selector, so both resolve Full with
    // the named reason after a verified baseline.
    let fx = Fixture::new("affected-parity");
    fx.write("pyproject.toml", PYPROJECT);
    fx.write(
        "util.py",
        "def util():\n    return 1\n# f1\n# f2\n# f3\n# f4\n",
    );
    for i in 0..4 {
        fx.write(&format!("filler{i}.py"), &format!("X{i} = {i}\n"));
    }
    fx.write(
        "test_util.py",
        "from util import util\ndef test_u():\n    assert util() == 1\n",
    );
    // Verified baseline through the CLI (shared store).
    let (exit, out) = cli(&fx, &["run", "--runner", "pytest", "--json"]);
    assert_eq!(exit, 0, "baseline: {out}");

    fx.write(
        "util.py",
        "def util():\n    return 1\n# changed\n# f2\n# f3\n# f4\n",
    );
    let mut mcp = Mcp::start(&fx, &[]);
    mcp.initialize("2025-06-18");
    let plan = mcp.call("plan_tests", serde_json::json!({"runner": "pytest"}));
    let plan_sc = structured(&plan);
    assert_eq!(plan_sc["command"], "plan", "plan envelope: {plan_sc}");
    assert_eq!(plan_sc["data"]["spawns"], false);
    assert_eq!(
        plan_sc["data"]["scope"]["kind"], "full",
        "pytest plan: {plan_sc}"
    );
    let plan_scope = plan_sc["data"]["scope"].clone();
    assert!(
        plan_scope["reasons"]
            .as_array()
            .unwrap_or_else(|| panic!("plan reasons: {plan_scope}"))
            .iter()
            .any(|r| r.as_str() == Some("pytest_no_default_selector")),
        "plan reasons: {plan_scope}"
    );

    let run = mcp.call(
        "run_tests",
        serde_json::json!({"runner": "pytest", "affected": true}),
    );
    let run_sc = structured(&run);
    assert_eq!(
        run_sc["status"]["scope"], plan_scope,
        "MCP affected run scope must equal plan scope: {run_sc}"
    );
    assert_eq!(run_sc["status"]["exit_code"], 0, "run: {run_sc}");
    mcp.shutdown();
    fx.cleanup();
}

#[test]
fn mcp_verify_never_loads_plugins() {
    // VAL-PLUGIN-005: MCP run_tests{verify:true} never loads a
    // reporter plugin (and the schema exposes no plugin param).
    let pytest_ok = Command::new("python3")
        .args(["-c", "import pytest"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !pytest_ok {
        eprintln!("skipping: python3+pytest unavailable");
        return;
    }
    let fx = Fixture::new("mcppluginverify");
    fx.write("test_ok.py", "def test_add():\n    assert 1 + 1 == 2\n");
    let attempts = fx.dir.join("attempts.log");
    fx.write(
        "fasttest_reporter.py",
        &format!(
            "open({:?}, 'a').write('attempt\\n')\nraise RuntimeError('shadow plugin must never load')\n",
            attempts.to_string_lossy()
        ),
    );
    let mut mcp = Mcp::start(&fx, &[]);
    mcp.initialize("2025-06-18");
    mcp.send(serde_json::json!({
        "jsonrpc": "2.0", "id": 9877, "method": "tools/list", "params": {}
    }));
    let frame = mcp.recv_for(
        |f| f.get("id") == Some(&serde_json::json!(9877)),
        Duration::from_secs(30),
        "tools/list response",
    );
    let run_tests = frame["result"]["tools"]
        .as_array()
        .and_then(|ts| ts.iter().find(|t| t["name"] == "run_tests"))
        .unwrap_or_else(|| panic!("run_tests tool: {frame}"));
    assert!(
        run_tests["inputSchema"]["properties"]
            .get("plugin")
            .is_none(),
        "MCP schema must not expose a plugin param (CLI-only, ADR-017)"
    );
    let res = mcp.call(
        "run_tests",
        serde_json::json!({"runner": "pytest", "verify": true}),
    );
    let sc = structured(&res);
    assert_eq!(sc["status"]["phase"], "done", "verify run: {res}");
    assert_eq!(
        sc["status"]["exit_code"], 0,
        "verify pass is verified (exit 0): {sc}"
    );
    assert!(
        !attempts.exists(),
        "verify must never load the reporter plugin"
    );
    mcp.shutdown();
    fx.cleanup();
}

/// VAL-EXEC-008 over MCP: a fast-writer flood must stop at the cap and
/// the limit detail must be observable in `structuredContent` (the
/// same additive `data.raw.limit` object CLI `--json` carries), on
/// both the `run_tests` response and a later `get_run_status` read
/// reconstructed from `meta.json`.
#[test]
fn capped_run_surfaces_limit_on_mcp_envelopes() {
    let fx = Fixture::new("mcpoutputlimit");
    fx.write("pyproject.toml", PYPROJECT);
    // Pytest wrapper shape: a test that writes a 200 MB unbuffered
    // burst from the child's stdout and then passes. The runner is a
    // fake `pytest` on PATH, so the flood is deterministic and cheap;
    // small unbuffered writes finish in well under one 250 ms size
    // poll, which is exactly the shape the poll-only cap missed.
    let bin_dir = fx.dir.join("fakebin");
    std::fs::create_dir_all(&bin_dir).unwrap_or_else(|e| panic!("mkdir fakebin: {e}"));
    let fake = bin_dir.join("pytest");
    std::fs::write(
        &fake,
        "#!/bin/sh\nexec python3 -c 'import os\n\
         chunk=b\"x\"*1048576\n\
         n=200000000\n\
         while n>0:\n k=min(n,len(chunk)); os.write(1,chunk[:k]); n-=k'\n",
    )
    .unwrap_or_else(|e| panic!("write fake pytest: {e}"));
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(&fake, mode).unwrap_or_else(|e| panic!("chmod: {e}"));
    let path = format!(
        "{}:{}",
        bin_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    // The soft deadline must not beat a flood throttled by a busy disk.
    let mut mcp = Mcp::spawn(
        &fx.dir,
        &fx.state,
        &[("PATH", &path), ("FASTTEST_RUN_MCP_SOFT_DEADLINE", "120s")],
        &[],
    );
    mcp.initialize("2025-06-18");
    let res = mcp.call("run_tests", serde_json::json!({"runner": "pytest"}));
    let sc = structured(&res);
    assert_eq!(
        sc["status"]["exit_code"], 4,
        "fast flood is output_limit over MCP: {sc}"
    );
    assert_eq!(sc["status"]["verdict"], "output_limit");
    assert_eq!(sc["status"]["verified"], false);
    let limit = &sc["data"]["raw"]["limit"];
    assert_eq!(limit["reason"], "max_raw_bytes", "limit reason: {sc}");
    assert_eq!(limit["cap_bytes"], 64 * 1024 * 1024);
    assert!(
        limit["overshoot_bytes"].as_u64().unwrap_or(0) > 0,
        "over-cap bytes recorded: {sc}"
    );
    assert_eq!(limit["truncated"], true);
    let stdout_bytes = sc["data"]["raw"]["stdout_bytes"]
        .as_u64()
        .unwrap_or_else(|| panic!("stdout_bytes: {sc}"));
    assert!(
        stdout_bytes <= 64 * 1024 * 1024,
        "MCP envelope raw {stdout_bytes} exceeds the cap"
    );

    // A later read rebuilds the envelope from meta.json; the limit must
    // still be there (it is not only a live-process detail).
    let run_id = sc["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("run_id: {sc}"))
        .to_owned();
    let again = mcp.call(
        "get_run_status",
        serde_json::json!({"run_id": run_id, "wait_s": 50}),
    );
    let sc2 = structured(&again);
    assert_eq!(sc2["status"]["exit_code"], 4, "re-read terminal: {sc2}");
    assert_eq!(
        sc2["data"]["raw"]["limit"]["reason"], "max_raw_bytes",
        "limit survives the meta round-trip: {sc2}"
    );
    mcp.shutdown();
    fx.cleanup();
}

/// VAL-STORE-003 over MCP: a supervisor killed mid-run leaves a stale
/// `running` row; the next run's supervisor recovers it, records the
/// ids on its own `meta.json`, and `get_run_status` (reconstructed
/// from that meta, after the recovering process is gone) still
/// carries the `store_recovered` warning with the abandoned id.
#[test]
fn recovered_run_surfaces_store_recovered_over_mcp() {
    let fx = Fixture::new("mcprecovery");
    fx.write("pyproject.toml", PYPROJECT);
    fx.write(
        "test_slow.py",
        "import time\n\ndef test_slow():\n    time.sleep(60)\n",
    );
    let mut mcp = Mcp::start(&fx, &[]);
    mcp.initialize("2025-06-18");
    let started = mcp.call(
        "run_tests",
        serde_json::json!({"runner": "pytest", "detach": true}),
    );
    let killed_id = structured(&started)["data"]["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("detached run_id: {started}"))
        .to_owned();

    // Wait until the store row exists, then kill the recorded
    // supervisor (the `__supervise` process) hard.
    let meta_path = fx.state.join("runs").join(&killed_id).join("meta.json");
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut pid = None;
    while Instant::now() < deadline {
        if let Ok(text) = std::fs::read_to_string(&meta_path)
            && let Ok(meta) = serde_json::from_str::<serde_json::Value>(&text)
            && let Some(p) = meta["supervisor_pid"].as_i64()
        {
            pid = Some(p);
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let pid = pid.unwrap_or_else(|| panic!("supervisor pid never recorded in {meta_path:?}"));
    let killed = Command::new("kill")
        .args(["-9", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    assert!(killed, "killing supervisor {pid} failed");
    // SIGKILL lands only when the process leaves uninterruptible
    // sleep (an fsync on a loaded disk can hold it there for
    // seconds); until then it is alive and its run still counts.
    let gone = Instant::now() + Duration::from_secs(30);
    while Instant::now() < gone
        && std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| {
            s.rfind(')')
                .and_then(|c| s[c + 2..].split_whitespace().next())
                .is_some_and(|st| st != "Z" && st != "X")
        })
    {
        std::thread::sleep(Duration::from_millis(50));
    }
    mcp.shutdown();

    // New server, new run: its supervisor's writer open recovers the
    // stale row, and the run's meta records the ids.
    fx.write("test_slow.py", "def test_fast():\n    assert True\n");
    let mut mcp2 = Mcp::start(&fx, &[]);
    mcp2.initialize("2025-06-18");
    let fresh = mcp2.call("run_tests", serde_json::json!({"runner": "pytest"}));
    let fresh_sc = structured(&fresh);
    assert_eq!(fresh_sc["status"]["phase"], "done", "fresh run: {fresh}");
    let fresh_id = fresh_sc["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("fresh run_id: {fresh}"))
        .to_owned();

    // Reconstructed from meta.json (no live producing process).
    let again = mcp2.call(
        "get_run_status",
        serde_json::json!({"run_id": fresh_id, "wait_s": 50}),
    );
    let sc = structured(&again);
    let recovered = sc["warnings"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|w| w["code"] == "store_recovered")
        .unwrap_or_else(|| panic!("store_recovered missing over MCP: {sc}"));
    assert_eq!(
        recovered["ids"],
        serde_json::json!([killed_id]),
        "warning carries the abandoned run id: {sc}"
    );

    // The abandoned run itself has no invented verdict.
    let abandoned = mcp2.call(
        "get_run_status",
        serde_json::json!({"run_id": killed_id, "wait_s": 0}),
    );
    let ab = structured(&abandoned);
    assert_eq!(ab["status"]["phase"], "abandoned", "{ab}");
    assert!(
        ab["status"]
            .get("verdict")
            .is_none_or(serde_json::Value::is_null),
        "abandoned run must carry no verdict: {ab}"
    );
    mcp2.shutdown();
    fx.cleanup();
}
