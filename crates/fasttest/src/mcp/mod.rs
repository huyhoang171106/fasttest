//! Hand-written MCP stdio server (ADR-002, CONTRACTS §3):
//! one stdin reader thread, one stdout writer thread fed by an
//! mpsc channel (frames never interleave), a worker pool of
//! `min(4, ncpu)` for `tools/call`, a cancel map keyed by
//! request id, and a 4 MiB frame cap. This module calls only
//! `service` (verify.sh boundary gate): all execution, trust,
//! allowlist and rendering live there.

pub mod tools;

/// Module marker (kept for the binary skeleton in `main.rs`).
pub const MODULE: &str = "mcp";

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};

/// Newest-first const protocol list (ADR-002): negotiation picks
/// the newest version both sides support.
pub const PROTOCOL_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// Transport frame cap (ADR-002): frames larger than this are
/// rejected without executing anything embedded in them.
pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

/// One in-flight request's run registration (cancel map).
#[derive(Debug, Clone)]
pub struct ActiveInfo {
    pub run_id: String,
    pub detached: bool,
    pub supervisor_pid: u32,
}

/// State shared by reader, workers and writer.
pub struct Shared {
    pub root: PathBuf,
    pub state_dir: Option<PathBuf>,
    /// Request keys cancelled via `notifications/cancelled`
    /// (responses for these ids are suppressed even if queued).
    pub suppressed: Arc<Mutex<HashSet<String>>>,
    /// Request key → active run (for cancel routing).
    pub active: Arc<Mutex<HashMap<String, ActiveInfo>>>,
    /// Serializes run-limit check → spawn → registration so two
    /// pipelined requests cannot both pass the limit before
    /// either registers. Held only across admission, never
    /// across waiting for the run to finish.
    pub run_gate: Arc<Mutex<()>>,
}

impl Shared {
    /// Lock the admission gate (poison-tolerant, like the other
    /// shared maps). Hold only across check → spawn → register.
    pub fn lock_run_gate(&self) -> std::sync::MutexGuard<'_, ()> {
        self.run_gate.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn is_suppressed(&self, key: &str) -> bool {
        self.suppressed
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains(key)
    }
}

pub type WriterTx = Sender<(Option<String>, String)>;

struct Job {
    id: serde_json::Value,
    key: String,
    params: serde_json::Value,
    progress_token: Option<serde_json::Value>,
    writer: WriterTx,
}

fn request_key(id: &serde_json::Value) -> String {
    match id {
        serde_json::Value::String(s) => format!("s:{s}"),
        serde_json::Value::Number(n) => format!("n:{n}"),
        _ => "null".to_owned(),
    }
}

fn frame_result(id: &serde_json::Value, result: serde_json::Value) -> String {
    serde_json::json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string()
}

fn frame_error(id: &serde_json::Value, code: i64, message: &str) -> String {
    serde_json::json!({
        "jsonrpc": "2.0", "id": id,
        "error": {"code": code, "message": message},
    })
    .to_string()
}

/// Negotiate the protocol version: the newest supported version
/// the client also offers. No common version is an error, never
/// a silent downgrade to an invented version (VAL-MCP-009).
fn negotiate(params: &serde_json::Value) -> Result<&'static str, String> {
    match params.get("protocolVersion") {
        None | Some(serde_json::Value::Null) => Ok(PROTOCOL_VERSIONS[0]),
        Some(serde_json::Value::String(offered)) => PROTOCOL_VERSIONS
            .iter()
            .find(|v| **v == offered.as_str())
            .copied()
            .ok_or_else(|| format!("unsupported protocol version {offered:?}")),
        Some(serde_json::Value::Array(offers)) => {
            let offered: Vec<&str> = offers.iter().filter_map(|o| o.as_str()).collect();
            PROTOCOL_VERSIONS
                .iter()
                .find(|v| offered.contains(*v))
                .copied()
                .ok_or_else(|| "no common protocol version".to_owned())
        }
        Some(other) => Err(format!("bad protocolVersion {other}")),
    }
}

enum FrameRead {
    Eof,
    Frame(Vec<u8>),
    Oversized,
    Partial(Vec<u8>),
}

/// Read one newline-delimited frame, enforcing the 4 MiB cap
/// without buffering an unbounded line: oversized frames are
/// consumed to their newline and reported, never executed.
fn read_frame(reader: &mut impl BufRead) -> FrameRead {
    let mut buf: Vec<u8> = Vec::new();
    let mut oversized = false;
    loop {
        let avail = match reader.fill_buf() {
            Ok(a) => a,
            Err(_) => return FrameRead::Eof,
        };
        if avail.is_empty() {
            if oversized {
                return FrameRead::Oversized;
            }
            if buf.is_empty() {
                return FrameRead::Eof;
            }
            return FrameRead::Partial(std::mem::take(&mut buf));
        }
        let newline = avail.iter().position(|&b| b == b'\n');
        let take = newline.map_or(avail.len(), |p| p + 1);
        if !oversized {
            if buf.len() + take > MAX_FRAME_BYTES {
                oversized = true;
                buf.clear();
            } else {
                buf.extend_from_slice(&avail[..take]);
            }
        }
        reader.consume(take);
        if newline.is_some() {
            return if oversized {
                FrameRead::Oversized
            } else {
                FrameRead::Frame(buf)
            };
        }
    }
}

fn handle_cancelled(shared: &Shared, params: &serde_json::Value) {
    let Some(rid) = params.get("requestId").or_else(|| params.get("id")) else {
        return;
    };
    let key = request_key(rid);
    shared
        .suppressed
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(key.clone());
    // `notifications/cancelled` cancels only non-detached runs
    // (CONTRACTS §3); unknown/finished ids are a no-op.
    let info = shared
        .active
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&key)
        .cloned();
    if let Some(info) = info
        && !info.detached
    {
        crate::service::detached::signal_supervisor(info.supervisor_pid);
    }
}

/// MCP stdio server entry (`fasttest mcp`). Runs until stdin EOF.
pub fn serve(root: &Path, state_dir: Option<PathBuf>) -> i32 {
    let shared = Arc::new(Shared {
        root: root.to_path_buf(),
        state_dir,
        suppressed: Arc::new(Mutex::new(HashSet::new())),
        active: Arc::new(Mutex::new(HashMap::new())),
        run_gate: Arc::new(Mutex::new(())),
    });

    // Writer thread: the only stdout writer, so frames (including
    // progress notifications) never interleave. It also enforces
    // the cancel race: a queued response for a cancelled request
    // id is dropped here even if the worker already produced it.
    let (writer_tx, writer_rx) = channel::<(Option<String>, String)>();
    let suppressed_for_writer = shared.suppressed.clone();
    let writer_thread = std::thread::spawn(move || {
        let stdout = std::io::stdout();
        let mut out = stdout.lock();
        while let Ok((key, frame)) = writer_rx.recv() {
            if let Some(key) = &key
                && suppressed_for_writer
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .contains(key)
            {
                continue;
            }
            if out.write_all(frame.as_bytes()).is_err() {
                break;
            }
            if out.write_all(b"\n").is_err() || out.flush().is_err() {
                break;
            }
        }
    });

    // Worker pool for tools/call (ADR-002: min(4, ncpu)).
    let (job_tx, job_rx) = channel::<Job>();
    let job_rx = Arc::new(Mutex::new(job_rx));
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, 4);
    let mut worker_threads = Vec::new();
    for _ in 0..workers {
        let job_rx = job_rx.clone();
        let shared = shared.clone();
        worker_threads.push(std::thread::spawn(move || {
            loop {
                let job = {
                    let rx = job_rx.lock().unwrap_or_else(|p| p.into_inner());
                    rx.recv()
                };
                let Ok(job) = job else { break };
                let outcome = tools::handle_call(
                    &shared,
                    &job.params,
                    job.progress_token.clone(),
                    &job.writer,
                    &job.key,
                );
                let frame = match outcome {
                    tools::CallOutcome::Result(result) => frame_result(&job.id, result),
                    tools::CallOutcome::RpcError(code, message) => {
                        frame_error(&job.id, code, &message)
                    }
                    tools::CallOutcome::Suppress => continue,
                };
                let _ = job.writer.send((Some(job.key.clone()), frame));
            }
        }));
    }

    // Reader loop (this thread).
    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    loop {
        let frame = match read_frame(&mut reader) {
            FrameRead::Eof => break,
            FrameRead::Oversized => {
                let null = serde_json::Value::Null;
                let _ = writer_tx.send((
                    None,
                    frame_error(&null, -32600, "frame exceeds the 4 MiB cap"),
                ));
                continue;
            }
            FrameRead::Frame(bytes) | FrameRead::Partial(bytes) => bytes,
        };
        let text = String::from_utf8_lossy(&frame);
        let value: serde_json::Value = match serde_json::from_str(text.trim()) {
            Ok(v) => v,
            Err(_) => {
                let null = serde_json::Value::Null;
                let _ = writer_tx.send((None, frame_error(&null, -32700, "parse error")));
                continue;
            }
        };
        let Some(obj) = value.as_object() else {
            let null = serde_json::Value::Null;
            let _ = writer_tx.send((None, frame_error(&null, -32600, "invalid request")));
            continue;
        };
        let method = obj.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let params = obj
            .get("params")
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        let Some(id) = obj.get("id").cloned() else {
            // Notification: only cancellation is actionable.
            if method == "notifications/cancelled" {
                handle_cancelled(&shared, &params);
            }
            continue;
        };
        match method {
            "initialize" => {
                let frame = match negotiate(&params) {
                    Ok(version) => frame_result(
                        &id,
                        serde_json::json!({
                            "protocolVersion": version,
                            "capabilities": {"tools": {}},
                            "instructions": MCP_INSTRUCTIONS,
                            "serverInfo": {
                                "name": "fasttest",
                                "version": env!("CARGO_PKG_VERSION"),
                            },
                        }),
                    ),
                    Err(msg) => frame_error(&id, -32602, &msg),
                };
                let _ = writer_tx.send((Some(request_key(&id)), frame));
            }
            "ping" => {
                let _ = writer_tx.send((
                    Some(request_key(&id)),
                    frame_result(&id, serde_json::json!({})),
                ));
            }
            "tools/list" => {
                let _ = writer_tx.send((
                    Some(request_key(&id)),
                    frame_result(&id, tools::tools_list()),
                ));
            }
            "tools/call" => {
                let progress_token = params
                    .get("_meta")
                    .and_then(|m| m.get("progressToken"))
                    .cloned();
                let job = Job {
                    key: request_key(&id),
                    id,
                    params,
                    progress_token,
                    writer: writer_tx.clone(),
                };
                if job_tx.send(job).is_err() {
                    break;
                }
            }
            _ => {
                let _ = writer_tx.send((
                    Some(request_key(&id)),
                    frame_error(&id, -32601, "method not found"),
                ));
            }
        }
    }

    // EOF: detached supervisors keep running (CONTRACTS §3);
    // in-flight workers finish or are abandoned with the process.
    drop(job_tx);
    drop(writer_tx);
    for t in worker_threads {
        let _ = t.join();
    }
    let _ = writer_thread.join();
    0
}

/// Server `instructions` (initialize result): the agent loop in one
/// breath, so clients that surface it need no extra prompt (ADR-030).
const MCP_INSTRUCTIONS: &str = "Test loop: run_tests with no args runs the full suite and returns failure groups (site file:line, message with expected/actual). Fix at the site, rerun_failed for the failed tests only, then run_tests again. exit_code 0 = green (verified for a full run; a run narrowed by args is a scoped pass, verified false); 7 = passed but unverified (rerun/affected), not a crash; 1 = test failures.";
