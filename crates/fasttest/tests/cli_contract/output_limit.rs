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
    assert_eq!(get_u64(&rec, "schema_version"), 1);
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
