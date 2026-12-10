//! VAL-STORE-008: corruption recovery renames the DB (never deletes
//! it); reindex rebuilds runs/groups/results from meta.json alone,
//! losslessly, with raw files untouched.

mod common;

use common::{TempDir, must, new_run, passing_derive, sample_group, sample_test_id};
use fasttest_core::{Outcome, RunPhase, ScopeKind};
use fasttest_store::{
    Completion, ManifestEntry, OccurrenceRecord, RecordGroup, ResultRecord, Store, Totals,
};

fn seed(dir: &std::path::Path) -> (fasttest_core::RunId, Vec<u8>) {
    let store = must(Store::open_writer(dir), "open seed");
    let run_id = must(store.begin_run(new_run()), "begin");
    let group = sample_group();
    must(
        store.record_results(
            &run_id,
            &[
                ResultRecord {
                    test: sample_test_id(),
                    attempt: 0,
                    outcome: Outcome::Failed,
                    duration_ms: Some(12),
                },
                ResultRecord {
                    test: fasttest_core::TestId {
                        name: "test_ok".to_owned(),
                        ..sample_test_id()
                    },
                    attempt: 0,
                    outcome: Outcome::Passed,
                    duration_ms: Some(3),
                },
            ],
        ),
        "results",
    );
    must(
        store.record_groups(
            &run_id,
            &[RecordGroup {
                group: group.clone(),
                rank: 1,
                fp_inputs: serde_json::json!({"site": "src/lib.rs:10"}),
                snippet: Some(serde_json::json!({"lines": ["boom"]})),
            }],
        ),
        "groups",
    );
    must(
        store.record_occurrences(
            &run_id,
            &[OccurrenceRecord {
                fp_strict: group.fp_strict.as_str().to_owned(),
                seq: 0,
                test: Some(sample_test_id()),
                raw_span: Some(fasttest_core::RawSpan {
                    stream: fasttest_core::RawStream::Stdout,
                    start: 0,
                    end: 10,
                }),
                frames: group.representative.frames.clone(),
            }],
        ),
        "occurrences",
    );
    must(
        store.record_manifest(
            &run_id,
            &[ManifestEntry {
                path: "src/lib.rs".to_owned(),
                mode: 0o100_644,
                digest: "d1".to_owned(),
            }],
        ),
        "manifest",
    );
    must(
        store.complete_run(
            &run_id,
            Completion {
                derive_input: passing_derive(ScopeKind::Full),
                totals: Some(Totals {
                    passed: 4,
                    failed: 1,
                    ..Totals::default()
                }),
                ended_at: Some(1_700_000_000_000),
                raw_bytes: Some(10),
                raw_limit: None,
            },
        ),
        "complete",
    );
    // Raw bytes as exec would have written them.
    let raw = b"boom raw bytes\n".to_vec();
    must(
        std::fs::write(dir.join("runs").join(run_id.as_str()).join("stdout"), &raw),
        "write raw",
    );
    (run_id, raw)
}

fn snapshot(store: &Store, run_id: &fasttest_core::RunId) -> String {
    let row = must(store.run_row(run_id), "row").unwrap_or_else(|| panic!("row missing"));
    let groups = must(store.groups(run_id), "groups");
    let results = must(store.results(run_id), "results");
    let occs = must(store.occurrences(run_id, &"a".repeat(64)), "occurrences");
    format!(
        "{row:?}|{groups:?}|{results:?}|{occs:?}|{:?}",
        must(store.phase(run_id), "phase")
    )
}

#[test]
fn reindex_after_db_deletion_reproduces_queries_identically() {
    let tmp = TempDir::new("reindexdel");
    let dir = tmp.join("state");
    let (run_id, raw) = seed(&dir);
    let before = {
        let store = must(Store::open_writer(&dir), "open before");
        snapshot(&store, &run_id)
    };

    // Delete the DB (and WAL sidecars): meta.json alone must rebuild.
    for suffix in ["state.db", "state.db-wal", "state.db-shm"] {
        let _ = std::fs::remove_file(dir.join(suffix));
    }
    let report = must(Store::reindex(&dir), "reindex");
    assert_eq!(report.runs_indexed, 1);
    assert_eq!(report.groups_indexed, 1);
    assert_eq!(report.results_indexed, 2);
    assert_eq!(report.occurrences_indexed, 1);
    assert_eq!(report.manifests_indexed, 1);
    assert!(
        report.skipped_metas.is_empty(),
        "{:?}",
        report.skipped_metas
    );
    assert_eq!(report.corrupt_backup, None);

    let store = must(Store::open_writer(&dir), "open after");
    assert_eq!(snapshot(&store, &run_id), before);
    // Raw untouched.
    let after_raw = must(
        std::fs::read(dir.join("runs").join(run_id.as_str()).join("stdout")),
        "read raw",
    );
    assert_eq!(after_raw, raw);
    // Status still rebuilds through derive from the meta basis.
    match must(store.phase(&run_id), "phase") {
        RunPhase::Done(status) => assert!(status.verified()),
        other => panic!("expected done, got {other:?}"),
    }
}

#[test]
fn corrupt_db_is_renamed_aside_and_reindex_restores() {
    let tmp = TempDir::new("reindexcorrupt");
    let dir = tmp.join("state");
    let (run_id, raw) = seed(&dir);
    let before = {
        let store = must(Store::open_writer(&dir), "open before");
        snapshot(&store, &run_id)
    };

    // Corrupt the DB file outright.
    must(
        std::fs::write(
            dir.join("state.db"),
            b"this is not sqlite at all, garbage garbage",
        ),
        "corrupt db",
    );
    for suffix in ["state.db-wal", "state.db-shm"] {
        let _ = std::fs::remove_file(dir.join(suffix));
    }

    let report = must(Store::reindex(&dir), "reindex corrupt");
    assert_eq!(report.runs_indexed, 1);
    let backup = report
        .corrupt_backup
        .clone()
        .unwrap_or_else(|| panic!("corrupt DB was not renamed aside"));
    assert!(backup.is_file(), "backup missing: {backup:?}");
    assert!(
        backup
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .starts_with("state.db.corrupt-"),
        "unexpected backup name {backup:?}"
    );
    // The renamed-aside bytes are the corrupt bytes (kept, not lost).
    assert_eq!(
        must(std::fs::read(&backup), "read backup"),
        b"this is not sqlite at all, garbage garbage"
    );

    let store = must(Store::open_writer(&dir), "open after");
    assert_eq!(snapshot(&store, &run_id), before);
    let after_raw = must(
        std::fs::read(dir.join("runs").join(run_id.as_str()).join("stdout")),
        "read raw",
    );
    assert_eq!(after_raw, raw);
}

#[test]
fn opening_a_corrupt_db_renames_it_and_starts_fresh_with_flag() {
    let tmp = TempDir::new("open-corrupt");
    let dir = tmp.join("state");
    must(std::fs::create_dir_all(&dir), "mkdir");
    must(
        std::fs::write(dir.join("state.db"), b"garbage, definitely not sqlite"),
        "write garbage",
    );

    let store = must(Store::open_writer(&dir), "open corrupt");
    let backup = store
        .recovered_from_corruption()
        .unwrap_or_else(|| panic!("corruption recovery not flagged"));
    assert!(backup.is_file());
    assert_eq!(must(store.last_run_id(), "last"), None);
    drop(store);
    // Fresh DB beside the preserved corrupt file.
    assert!(dir.join("state.db").is_file());
    assert_ne!(
        must(std::fs::read(dir.join("state.db")), "read fresh"),
        b"garbage, definitely not sqlite"
    );
}

/// Overwrite `offset` with garbage while leaving the 16-byte SQLite
/// header intact (the torn-page / partial-disk-failure shape that
/// `looks_corrupt_file` cannot see). WAL sidecars are removed first
/// so the main file is the only thing a reader consults.
fn corrupt_mid_file(dir: &std::path::Path, offset: u64, garbage: &[u8]) {
    assert!(
        dir.join("state.db").is_file(),
        "state.db must exist before corrupting"
    );
    for suffix in ["state.db-wal", "state.db-shm"] {
        let _ = std::fs::remove_file(dir.join(suffix));
    }
    use std::io::{Seek as _, SeekFrom, Write as _};
    let mut f = must(
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(dir.join("state.db")),
        "open db for corruption",
    );
    must(f.seek(SeekFrom::Start(offset)), "seek");
    must(f.write_all(garbage), "write garbage");
    must(f.sync_all(), "sync");
    // Header is still SQLite's: this is exactly the case the old
    // header sniff missed.
    let header = must(std::fs::read(dir.join("state.db")), "read header");
    assert_eq!(
        header.get(..16),
        Some(b"SQLite format 3\0".as_slice()),
        "corruption must leave a valid SQLite header"
    );
}

#[test]
fn header_valid_mid_file_corruption_is_recovered_by_open_writer() {
    let tmp = TempDir::new("midfile-open");
    let dir = tmp.join("state");
    let (run_id, _raw) = seed(&dir);
    let before = {
        let store = must(Store::open_writer(&dir), "open before");
        snapshot(&store, &run_id)
    };
    // A checkpointed DB is one file; garbage at a page boundary past
    // the header corrupts the btree without touching byte 0.
    corrupt_mid_file(&dir, 4096, &[0xde, 0xad, 0xbe, 0xef, 0x00, 0xff, 0xaa]);

    // Before the fix this open returned Err(sqlite ... malformed) and
    // left state.db un-renamed; now it is a corruption event.
    let store = must(Store::open_writer(&dir), "open mid-file corrupt");
    let backup = store
        .recovered_from_corruption()
        .unwrap_or_else(|| panic!("mid-file corruption not treated as corruption"))
        .to_path_buf();
    assert!(backup.is_file(), "corrupt DB must be preserved: {backup:?}");
    assert_eq!(
        must(std::fs::read(&backup), "read backup").get(4096),
        Some(&0xde),
        "renamed-aside bytes are the corrupt original"
    );
    // The runs survived: open rebuilt them from meta.json.
    assert_eq!(snapshot(&store, &run_id), before);
    drop(store);
    assert!(dir.join("state.db").is_file());
}

#[test]
fn header_valid_mid_file_corruption_reindex_recovers_losslessly() {
    let tmp = TempDir::new("midfile-reindex");
    let dir = tmp.join("state");
    let (run_id, raw) = seed(&dir);
    let before = {
        let store = must(Store::open_writer(&dir), "open before");
        snapshot(&store, &run_id)
    };
    corrupt_mid_file(&dir, 4096, &[0xde, 0xad, 0xbe, 0xef, 0x00, 0xff, 0xaa]);

    let report = must(Store::reindex(&dir), "reindex mid-file corrupt");
    assert_eq!(report.runs_indexed, 1);
    assert_eq!(report.groups_indexed, 1);
    assert_eq!(report.results_indexed, 2);
    assert!(
        report.skipped_metas.is_empty(),
        "{:?}",
        report.skipped_metas
    );
    let backup = report
        .corrupt_backup
        .clone()
        .unwrap_or_else(|| panic!("mid-file corrupt DB was not renamed aside"));
    assert!(backup.is_file(), "backup missing: {backup:?}");
    assert!(
        backup
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .starts_with("state.db.corrupt-"),
        "unexpected backup name {backup:?}"
    );

    let store = must(Store::open_writer(&dir), "open after");
    assert_eq!(snapshot(&store, &run_id), before);
    let after_raw = must(
        std::fs::read(dir.join("runs").join(run_id.as_str()).join("stdout")),
        "read raw",
    );
    assert_eq!(after_raw, raw, "raw files are never touched");
}
