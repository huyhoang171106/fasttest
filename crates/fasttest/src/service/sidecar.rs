//! `RankHint` sidecar invocation (ADR-016, VAL-ECO-003).
//!
//! Opt-in external process (CLI `--rank-hint` or user-global
//! `[run] sidecar` only; never repo config, never MCP) speaking
//! JSON over stdio under a 2 s timeout and 1 MiB output cap.
//! Input items carry REDACTED text only (the caller redacts).
//! Every failure — spawn error, timeout, oversize output,
//! non-zero exit, unparsable response — is an `Err` here; the
//! caller falls back to the deterministic rank order with a
//! `sidecar_failed` warning and keeps verdict/groups intact.
//! The returned ids are additionally post-validated by
//! `fasttest_core::validate_rank_hint` before use.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const SIDECAR_TIMEOUT: Duration = Duration::from_secs(2);
pub const SIDECAR_MAX_OUTPUT: u64 = 1024 * 1024;

/// Invoke the sidecar with `items` (id, redacted text) and return
/// the hinted id order. `scratch` is the run dir (stdout/stderr
/// are redirected to files there so output size is pollable).
pub fn invoke(
    path: &Path,
    items: &[(String, String)],
    scratch: &Path,
) -> Result<Vec<String>, String> {
    let request = serde_json::json!({
        "schema_version": fasttest_core::SCHEMA_VERSION,
        "query": "test failure severity ranking",
        "items": items
            .iter()
            .map(|(id, text)| serde_json::json!({"id": id, "text": text}))
            .collect::<Vec<_>>(),
    });
    let mut stdin_data =
        serde_json::to_vec(&request).map_err(|e| format!("sidecar request encode: {e}"))?;
    stdin_data.push(b'\n');

    let out_path = scratch.join("sidecar.stdout");
    let err_path = scratch.join("sidecar.stderr");
    let out_file =
        std::fs::File::create(&out_path).map_err(|e| format!("sidecar stdout file: {e}"))?;
    let err_file =
        std::fs::File::create(&err_path).map_err(|e| format!("sidecar stderr file: {e}"))?;

    let mut child = Command::new(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::from(out_file))
        .stderr(Stdio::from(err_file))
        .spawn()
        .map_err(|e| format!("sidecar spawn {}: {e}", path.display()))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&stdin_data);
        // Drop closes stdin: a one-shot request/response sidecar.
    }
    let deadline = Instant::now() + SIDECAR_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                let oversize = std::fs::metadata(&out_path)
                    .map(|m| m.len() > SIDECAR_MAX_OUTPUT)
                    .unwrap_or(false);
                if oversize || Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = std::fs::remove_file(&out_path);
                    let _ = std::fs::remove_file(&err_path);
                    return Err(if oversize {
                        "sidecar output exceeded 1 MiB cap".to_owned()
                    } else {
                        "sidecar timed out after 2 s".to_owned()
                    });
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => return Err(format!("sidecar wait: {e}")),
        }
    };
    let bytes = std::fs::read(&out_path).unwrap_or_default();
    let _ = std::fs::remove_file(&out_path);
    let _ = std::fs::remove_file(&err_path);
    if !status.success() {
        return Err(format!("sidecar exited {status}"));
    }
    if bytes.len() as u64 > SIDECAR_MAX_OUTPUT {
        return Err("sidecar output exceeded 1 MiB cap".to_owned());
    }
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|e| format!("sidecar response parse: {e}"))?;
    let arr = value
        .get("ids")
        .or_else(|| value.get("ranked_ids"))
        .and_then(|v| v.as_array())
        .ok_or_else(|| "sidecar response has no ids array".to_owned())?;
    let mut ids: Vec<String> = Vec::with_capacity(arr.len());
    for entry in arr {
        let Some(id) = entry.as_str() else {
            return Err("sidecar ids must be strings".to_owned());
        };
        ids.push(id.to_owned());
    }
    Ok(ids)
}
