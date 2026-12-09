//! VAL-STORE-007: two concurrent writer processes complete without
//! corruption or locking loss beyond busy handling. The helper test
//! is the subprocess entry point (env-gated); in a normal run it
//! returns immediately.

mod common;

use std::path::Path;

use common::{TempDir, must, new_run};
use fasttest_store::Store;

const HELPER_ENV: &str = "FASTTEST_STORE_TEST_WRITER";
const RUNS_PER_WRITER: usize = 25;

#[test]
fn concurrent_writer_helper() {
    let Ok(dir) = std::env::var(HELPER_ENV) else {
        return;
    };
    let store = must(Store::open_writer(Path::new(&dir)), "helper open");
    for _ in 0..RUNS_PER_WRITER {
        must(store.begin_run(new_run()), "helper begin_run");
    }
}

#[test]
fn two_concurrent_writers_complete_without_corruption() {
    if std::env::var(HELPER_ENV).is_ok() {
        return; // we are the helper
    }
    let tmp = TempDir::new("concurrent");
    let dir = tmp.join("state");
    let exe = must(std::env::current_exe(), "current exe");

    let mut children = Vec::new();
    for _ in 0..2 {
        let child = must(
            std::process::Command::new(&exe)
                .args(["--exact", "concurrent_writer_helper", "--nocapture"])
                .env(HELPER_ENV, &dir)
                .stdout(std::process::Stdio::null())
                .spawn(),
            "spawn writer",
        );
        children.push(child);
    }
    for child in &mut children {
        let status = must(child.wait(), "wait writer");
        assert!(status.success(), "writer failed: {status:?}");
    }

    // Count through a raw connection (an open_writer here would run
    // abandoned recovery and could mask rows; raw count is the
    // point: both writers' rows are really there).
    let conn = must(rusqlite::Connection::open(dir.join("state.db")), "raw open");
    let integrity: String = must(
        conn.query_row("PRAGMA integrity_check", [], |r| r.get(0)),
        "integrity_check",
    );
    assert_eq!(integrity, "ok");
    let n: i64 = must(
        conn.query_row("SELECT COUNT(*) FROM runs", [], |r| r.get(0)),
        "count runs",
    );
    assert_eq!(n, (2 * RUNS_PER_WRITER) as i64);
}
