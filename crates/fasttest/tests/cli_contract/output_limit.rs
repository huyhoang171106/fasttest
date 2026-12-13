//! VAL-EXEC-008 (T6) at the binary surface: the combined
//! `--max-raw-bytes` cap must stop a *fast* writer, not only one slow
//! enough for the supervisor's 250 ms size poll to observe.
//!
//! Before the fix a child that wrote its whole burst and exited inside
//! one poll window was recorded as a clean pass with the full burst on
//! disk (200 MB against the 64 MiB default, 90x against
//! `--max-raw-bytes 2MiB`), and a cap that did fire left its overshoot
//! only on `ExecOutcome`. The supervisor now re-checks the combined
//! size after the child exits and before parsing, records the burst as
//! `OutputLimit`, truncates the raw files back to the cap, and the
//! envelope carries `data.raw.limit` (additive, `schema_version` 1).

use super::common::{Fixture, get, get_str, get_u64};

/// One unbuffered write loop, no sleeps: the whole burst lands and the
/// child exits well inside one 250 ms poll window.
const FAST_WRITER: &str = "\
import os, sys

total = int(sys.argv[1])
chunk = b'x' * 1048576
while total > 0:
    n = min(total, len(chunk))
    os.write(1, chunk[:n])
    total -= n
";

fn combined_raw(env: &serde_json::Value) -> u64 {
    let raw = get(get(env, "data"), "raw");
    get_u64(raw, "stdout_bytes") + get_u64(raw, "stderr_bytes")
}

fn assert_capped(fx: &Fixture, out: &super::common::Out, cap: u64, burst: u64) {
    assert_eq!(
        out.exit, 4,
        "fast flood must exit 4 output_limit: {}",
        out.stdout
    );
    let env = out.json();
    let status = get(&env, "status");
    assert_eq!(get_str(status, "verdict"), "output_limit");
    assert_eq!(get_u64(status, "exit_code"), 4);
    assert!(!super::common::get_bool(status, "verified"));

    let raw = get(get(&env, "data"), "raw");
    let limit = get(raw, "limit");
    assert_eq!(
        get_str(limit, "reason"),
        "max_raw_bytes",
        "limit reason on the envelope: {env}"
    );
    assert_eq!(get_u64(limit, "cap_bytes"), cap);
    assert!(
        get_u64(limit, "overshoot_bytes") > 0,
        "the over-cap bytes are recorded: {env}"
    );
    // When the burst finished inside one poll window, the post-exit
    // check is what caught it and the whole burst is the overshoot.
    // On a loaded machine the 250 ms poll may fire first; the cap held
    // either way, which is what the rest of this test asserts. (The
    // synthesis decision itself is unit-tested in fasttest-exec.)
    if super::common::get_bool(limit, "after_exit") {
        assert_eq!(
            get_u64(limit, "overshoot_bytes"),
            burst - cap,
            "a burst only the post-exit check saw records the whole overrun"
        );
    }
    assert!(
        super::common::get_bool(limit, "truncated"),
        "an over-cap artifact is cut back so it is bounded"
    );

    // Bounded artifact: the envelope counts and the file on disk both
    // stop at the cap (not 200 MB, and not far below the cap).
    let combined = combined_raw(&env);
    assert!(
        combined <= cap,
        "envelope raw {combined} exceeds cap {cap}: {env}"
    );
    assert!(
        combined >= cap - 64 * 1024,
        "raw truncated far below the cap ({combined} vs {cap})"
    );
    let run_id = get_str(&env, "run_id");
    let stdout = fx.state.join("runs").join(run_id).join("stdout");
    let on_disk = std::fs::metadata(&stdout)
        .map(|m| m.len())
        .unwrap_or_else(|e| panic!("stat {}: {e}", stdout.display()));
    assert!(
        on_disk <= cap,
        "on-disk raw {on_disk} exceeds cap {cap} ({})",
        stdout.display()
    );
}

/// Default 64 MiB cap against a 200 MB unbuffered burst written in
/// many small writes (the reported shape).
#[test]
fn fast_writer_flood_default_cap_is_capped() {
    let fx = Fixture::new("capdefault");
    fx.write("spew.py", FAST_WRITER);
    let out = fx.ft(&["wrap", "--json", "--", "python3", "spew.py", "200000000"]);
    assert_capped(&fx, &out, 64 * 1024 * 1024, 200_000_000);
    fx.cleanup();
}

/// `--max-raw-bytes 2MiB` against the same 200 MB burst: before the
/// fix this recorded 188696508 bytes on disk (90x the cap).
#[test]
fn fast_writer_flood_small_cap_is_capped() {
    let fx = Fixture::new("captiny");
    let script = "exec head -c 200000000 /dev/zero";
    let out = fx.ft(&[
        "wrap",
        "--max-raw-bytes",
        "2MiB",
        "--json",
        "--",
        "sh",
        "-c",
        script,
    ]);
    assert_capped(&fx, &out, 2 * 1024 * 1024, 200_000_000);
    fx.cleanup();
}

/// A fast writer under the cap is untouched: no `limit` object, exact
/// raw counts, normal unverified `wrap` exit.
#[test]
fn fast_writer_under_cap_is_untouched() {
    let fx = Fixture::new("capunder");
    let out = fx.ft(&[
        "wrap",
        "--json",
        "--",
        "sh",
        "-c",
        "exec head -c 60000000 /dev/zero",
    ]);
    assert_eq!(out.exit, 7, "wrap is never verified: {}", out.stdout);
    let env = out.json();
    assert_eq!(get_str(get(&env, "status"), "verdict"), "passed");
    assert_eq!(combined_raw(&env), 60_000_000);
    let raw = get(get(&env, "data"), "raw");
    assert!(
        raw.get("limit").is_none(),
        "no limit detail for a run under the cap: {env}"
    );
    fx.cleanup();
}

/// The cap detail survives the meta round-trip: a later read of the
/// same run rebuilds the terminal envelope from `meta.json` (what MCP
/// `get_run_status` and `export` do) and reports the same limit, while
/// the raw file on disk stays bounded.
#[test]
fn capped_run_limit_is_stored_and_readable_later() {
    let fx = Fixture::new("capstore");
    let out = fx.ft(&[
        "wrap",
        "--max-raw-bytes",
        "2MiB",
        "--json",
        "--",
        "sh",
        "-c",
        "exec head -c 200000000 /dev/zero",
    ]);
    assert_eq!(out.exit, 4, "{}", out.stdout);
    let run_id = get_str(&out.json(), "run_id").to_owned();

    // meta.json is the reindex basis: the limit must be recorded there.
    let meta_path = fx.state.join("runs").join(&run_id).join("meta.json");
    let meta: serde_json::Value = serde_json::from_slice(
        &std::fs::read(&meta_path).unwrap_or_else(|e| panic!("read meta: {e}")),
    )
    .unwrap_or_else(|e| panic!("parse meta: {e}"));
    assert_eq!(
        get_u64(get(&meta, "raw_limit"), "cap_bytes"),
        2 * 1024 * 1024,
        "meta records the cap: {meta}"
    );
    assert_eq!(get_str(get(&meta, "raw_limit"), "reason"), "max_raw_bytes");
    assert!(
        super::common::get_bool(get(&meta, "raw_limit"), "truncated"),
        "meta records the cut-back of the over-cap artifact"
    );
    let stored_raw = get_u64(&meta, "raw_bytes");
    assert!(
        stored_raw <= 2 * 1024 * 1024,
        "stored raw_bytes {stored_raw} exceeds the cap"
    );

    // `reindex` rebuilds every row from meta.json alone; the run must
    // stay readable and bounded after that round-trip.
    let reindex = fx.ft(&["reindex", "--json"]);
    assert_eq!(reindex.exit, 0, "{}", reindex.stdout);
    let reread = fx.ft(&["failures", &run_id, "--json"]);
    assert_eq!(reread.exit, 0, "{}", reread.stdout);
    let stdout = fx.state.join("runs").join(&run_id).join("stdout");
    assert!(
        std::fs::metadata(&stdout)
            .map(|m| m.len())
            .unwrap_or(u64::MAX)
            <= 2 * 1024 * 1024,
        "raw file {} grew past the cap",
        stdout.display()
    );
    fx.cleanup();
}

/// VAL-ECO-001 lossless projection: `export` renders the stored
/// `raw_limit` as `raw.limit` on the JSONL record, field for field,
/// so a capped run's sink line is a lossless projection of
/// `meta.json` (the same shape the run envelope shows as
/// `data.raw.limit`). An uncapped run omits the object entirely,
/// exactly like `meta.json`; `schema_version` stays 1 because the
/// field is additive and optional.
#[test]
fn export_carries_raw_limit_for_capped_runs_only() {
    let fx = Fixture::new("capexport");
    let capped = fx.ft(&[
        "wrap",
        "--max-raw-bytes",
        "2MiB",
        "--json",
        "--",
        "sh",
        "-c",
        "exec head -c 200000000 /dev/zero",
    ]);
    assert_eq!(capped.exit, 4, "{}", capped.stdout);
    let capped_id = get_str(&capped.json(), "run_id").to_owned();
    let under = fx.ft(&[
        "wrap",
        "--json",
        "--",
        "sh",
        "-c",
        "exec head -c 1000 /dev/zero",
    ]);
    assert_eq!(under.exit, 7, "wrap is never verified: {}", under.stdout);
    let under_id = get_str(&under.json(), "run_id").to_owned();

    // meta.json is the source record: the export must project it
    // without dropping the cap detail.
    let meta_path = fx.state.join("runs").join(&capped_id).join("meta.json");
    let meta: serde_json::Value = serde_json::from_slice(
        &std::fs::read(&meta_path).unwrap_or_else(|e| panic!("read meta: {e}")),
    )
    .unwrap_or_else(|e| panic!("parse meta: {e}"));
    let stored_limit = get(&meta, "raw_limit");

    let out = fx.ft(&["export", &capped_id]);
    assert_eq!(out.exit, 0, "export: {} {}", out.stdout, out.stderr);
    let rec: serde_json::Value = serde_json::from_str(out.stdout.trim())
        .unwrap_or_else(|e| panic!("export line parses: {e}\n{}", out.stdout));
    assert_eq!(get_u64(&rec, "schema_version"), 2);
    let limit = get(get(&rec, "raw"), "limit");
    assert_eq!(
        limit, stored_limit,
        "export raw.limit is a lossless projection of meta raw_limit: {rec}"
    );
    for key in [
        "reason",
        "cap_bytes",
        "overshoot_bytes",
        "truncated",
        "after_exit",
    ] {
        assert_eq!(
            get(limit, key),
            get(stored_limit, key),
            "export raw.limit.{key} matches meta: {rec}"
        );
    }
    assert_eq!(get_str(limit, "reason"), "max_raw_bytes");

    let out = fx.ft(&["export", &under_id]);
    assert_eq!(out.exit, 0, "export: {} {}", out.stdout, out.stderr);
    let rec: serde_json::Value = serde_json::from_str(out.stdout.trim())
        .unwrap_or_else(|e| panic!("export line parses: {e}\n{}", out.stdout));
    assert!(
        rec.get("raw").is_none(),
        "an uncapped run's export omits raw.limit entirely: {rec}"
    );
    fx.cleanup();
}

/// `raw` still serves the retained prefix: the truncated artifact is
/// the head of the stream, never empty.
#[test]
fn capped_run_raw_is_the_stream_prefix() {
    let fx = Fixture::new("capprefix");
    // Distinct byte values so the retained prefix is identifiable.
    let out = fx.ft(&[
        "wrap",
        "--max-raw-bytes",
        "2MiB",
        "--json",
        "--",
        "sh",
        "-c",
        "exec head -c 8000000 /dev/zero | tr '\\0' 'A'",
    ]);
    assert_eq!(out.exit, 4, "{}", out.stdout);
    let run_id = get_str(&out.json(), "run_id").to_owned();
    let read = fx.ft(&[
        "raw", &run_id, "--stream", "stdout", "--offset", "0", "--len", "4096",
    ]);
    assert_eq!(read.exit, 0, "{}", read.stdout);
    let bytes = read.stdout.as_bytes();
    assert!(!bytes.is_empty(), "raw read of the capped run is empty");
    assert!(
        bytes.iter().all(|b| *b == b'A' || b.is_ascii_whitespace()),
        "retained prefix is the stream head, got {:?}",
        &bytes[..bytes.len().min(32)]
    );
    fx.cleanup();
}

fn has_warning(env: &serde_json::Value, code: &str) -> bool {
    env.get("warnings")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|arr| {
            arr.iter()
                .any(|w| w.get("code").and_then(serde_json::Value::as_str) == Some(code))
        })
}

/// Regression (scrutiny finding 3, VAL-EXEC-004 + VAL-EXEC-008):
/// a timeout run that writes past `--max-raw-bytes` must NEVER silently
/// truncate: the envelope carries `output_truncated` warning AND
/// `data.raw.limit`, `meta.json` persists `raw_limit`, `export` projects
/// it, and the SIGINT flush marker at the stream tail survives.
#[test]
fn timeout_over_cap_reports_cut_on_envelope_and_meta_and_preserves_flush_tail() {
    let fx = Fixture::new("captimeout");
    let script = "trap 'head -c 1500000 /dev/zero | tr \"\\0\" \"T\"; echo flush-marker; exit 0' INT; \
                  echo head-start; while :; do sleep 0.05; done";
    // The trap flushes 1.5 MB; under parallel IO load that can outlast
    // the default 2 s grace and SIGTERM cuts the marker.
    let state = fx.state.to_string_lossy().into_owned();
    let out = fx.run(
        &[
            "wrap",
            "--state-dir",
            &state,
            "--max-raw-bytes",
            "1MiB",
            "--timeout",
            "1s",
            "--json",
            "--",
            "sh",
            "-c",
            script,
        ],
        &fx.dir,
        &[("FASTTEST_RUN_GRACE", "120s")],
    );
    assert_eq!(out.exit, 4, "timeout must exit 4: {}", out.stdout);
    let env = out.json();
    assert_eq!(get_str(get(&env, "status"), "verdict"), "timeout");
    assert!(
        has_warning(&env, "output_truncated"),
        "truncated timeout run must emit output_truncated warning: {env}"
    );
    let raw = get(get(&env, "data"), "raw");
    let limit = get(raw, "limit");
    assert_eq!(get_u64(limit, "cap_bytes"), 1024 * 1024);
    assert!(
        get_u64(limit, "overshoot_bytes") > 0,
        "overshoot must be recorded on timeout cut: {env}"
    );
    assert!(
        super::common::get_bool(limit, "truncated"),
        "truncated must be true: {env}"
    );

    let run_id = get_str(&env, "run_id");
    let meta_path = fx.state.join("runs").join(run_id).join("meta.json");
    let meta: serde_json::Value = serde_json::from_slice(
        &std::fs::read(&meta_path).unwrap_or_else(|e| panic!("read meta: {e}")),
    )
    .unwrap_or_else(|e| panic!("parse meta: {e}"));
    let meta_limit = get(&meta, "raw_limit");
    assert!(super::common::get_bool(meta_limit, "truncated"));
    assert!(get_u64(meta_limit, "overshoot_bytes") > 0);

    let stdout_path = fx.state.join("runs").join(run_id).join("stdout");
    let stdout =
        std::fs::read_to_string(&stdout_path).unwrap_or_else(|e| panic!("read stdout: {e}"));
    assert!(
        stdout.len() as u64 <= 1024 * 1024,
        "stdout {} past 1MiB cap",
        stdout.len()
    );
    assert!(
        stdout.contains("flush-marker"),
        "SIGINT flush marker at tail must survive truncation"
    );
    fx.cleanup();
}

/// Regression (scrutiny finding 3): a cancelled run that writes past
/// `--max-raw-bytes` during its interrupt handler must report the cut
/// on the envelope (`output_truncated` + `data.raw.limit`) and in
/// `meta.json`, while preserving the flushed tail.
#[test]
fn cancel_over_cap_reports_cut_on_envelope_and_meta() {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let fx = Fixture::new("capcancel");
    let ready = fx.dir.join("ready");
    let script = format!(
        "trap 'head -c 1500000 /dev/zero | tr \"\\0\" \"K\"; echo cancel-marker; exit 0' INT; \
         : > {}; while :; do sleep 0.05; done",
        ready.display()
    );
    let state_arg = fx.state.to_string_lossy().into_owned();
    let mut child = Command::new(super::common::bin_path())
        .current_dir(&fx.dir)
        // The trap flushes 1.5 MB; under parallel IO load that can
        // outlast the default 2 s grace and SIGTERM cuts the marker.
        .env("FASTTEST_RUN_GRACE", "120s")
        .args([
            "wrap",
            "--state-dir",
            &state_arg,
            "--max-raw-bytes",
            "1MiB",
            "--timeout",
            "30s",
            "--json",
            "--",
            "sh",
            "-c",
            &script,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn fasttest: {e}"));

    let start = Instant::now();
    while !ready.exists() && start.elapsed() < Duration::from_secs(10) {
        if let Ok(Some(st)) = child.try_wait() {
            let out = child
                .wait_with_output()
                .unwrap_or_else(|e| panic!("collect exited fasttest: {e}"));
            panic!(
                "fasttest exited early ({st}): stdout={} stderr={}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    if !ready.exists() {
        let _ = child.kill();
        let out = child
            .wait_with_output()
            .unwrap_or_else(|e| panic!("collect timed out fasttest: {e}"));
        panic!(
            "child never signalled ready: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    std::thread::sleep(Duration::from_millis(50));
    let pid = child.id().to_string();
    let sig = Command::new("kill")
        .args(["-INT", &pid])
        .status()
        .unwrap_or_else(|e| panic!("kill -INT: {e}"));
    assert!(sig.success(), "kill -INT failed");

    let output = child
        .wait_with_output()
        .unwrap_or_else(|e| panic!("wait fasttest: {e}"));
    let stdout_str = String::from_utf8_lossy(&output.stdout).into_owned();
    assert_eq!(
        output.status.code(),
        Some(4),
        "interrupted/cancelled run must exit 4: {stdout_str} / {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let env: serde_json::Value = serde_json::from_str(stdout_str.trim())
        .unwrap_or_else(|e| panic!("parse json: {e}\n{stdout_str}"));
    assert_eq!(get_str(get(&env, "status"), "verdict"), "interrupted");
    assert!(
        has_warning(&env, "output_truncated"),
        "truncated cancelled run must emit output_truncated warning: {env}"
    );
    let limit = get(get(get(&env, "data"), "raw"), "limit");
    assert!(super::common::get_bool(limit, "truncated"));
    assert!(get_u64(limit, "overshoot_bytes") > 0);

    let run_id = get_str(&env, "run_id");
    let meta_path = fx.state.join("runs").join(run_id).join("meta.json");
    let meta: serde_json::Value = serde_json::from_slice(
        &std::fs::read(&meta_path).unwrap_or_else(|e| panic!("read meta: {e}")),
    )
    .unwrap_or_else(|e| panic!("parse meta: {e}"));
    assert!(super::common::get_bool(
        get(&meta, "raw_limit"),
        "truncated"
    ));
    assert!(get_u64(get(&meta, "raw_limit"), "overshoot_bytes") > 0);

    let raw_stdout = std::fs::read_to_string(fx.state.join("runs").join(run_id).join("stdout"))
        .unwrap_or_else(|e| panic!("read raw stdout: {e}"));
    assert!(raw_stdout.len() as u64 <= 1024 * 1024);
    assert!(
        raw_stdout.contains("cancel-marker"),
        "cancel flush marker at tail must survive truncation"
    );
    fx.cleanup();
}

/// Regression (scrutiny finding 3, VAL-EXEC-008): 31 KiB stderr
/// diagnosis followed by a 3 MB stdout flood at a 1 MiB cap must
/// preserve stderr bytes, report `output_truncated` + `data.raw.limit`,
/// and persist `raw_limit` in `meta.json`.
#[test]
fn fast_burst_reports_output_truncated_and_preserves_stderr_diagnosis() {
    let fx = Fixture::new("capstderr");
    let script = "import os\n\
                  msg = b'Error: cannot allocate memory\\n'\n\
                  os.write(2, msg * (31744 // len(msg) + 1))\n\
                  os.write(1, b'x' * 3000000)\n";
    fx.write("diag.py", script);
    let out = fx.ft(&[
        "wrap",
        "--max-raw-bytes",
        "1MiB",
        "--json",
        "--",
        "python3",
        "diag.py",
    ]);
    assert_eq!(out.exit, 4, "{}", out.stdout);
    let env = out.json();
    assert_eq!(get_str(get(&env, "status"), "verdict"), "output_limit");
    assert!(
        has_warning(&env, "output_truncated"),
        "truncated fast burst must emit output_truncated warning: {env}"
    );
    let raw = get(get(&env, "data"), "raw");
    let limit = get(raw, "limit");
    assert_eq!(get_str(limit, "reason"), "max_raw_bytes");
    assert!(super::common::get_bool(limit, "truncated"));
    assert!(get_u64(limit, "overshoot_bytes") > 0);
    let stderr_bytes = get_u64(raw, "stderr_bytes");
    assert!(
        stderr_bytes >= 31 * 1024,
        "stderr diagnosis must not be zeroed by stdout flood: {env}"
    );
    assert!(combined_raw(&env) <= 1024 * 1024);

    let run_id = get_str(&env, "run_id");
    let meta_path = fx.state.join("runs").join(run_id).join("meta.json");
    let meta: serde_json::Value = serde_json::from_slice(
        &std::fs::read(&meta_path).unwrap_or_else(|e| panic!("read meta: {e}")),
    )
    .unwrap_or_else(|e| panic!("parse meta: {e}"));
    assert!(super::common::get_bool(
        get(&meta, "raw_limit"),
        "truncated"
    ));
    let stderr_text = std::fs::read_to_string(fx.state.join("runs").join(run_id).join("stderr"))
        .unwrap_or_else(|e| panic!("read stderr: {e}"));
    assert!(stderr_text.contains("Error: cannot allocate memory"));
    fx.cleanup();
}
