//! VAL-STORE-001/002/007: migration 0001 is exactly CONTRACTS §6,
//! forward-only one transaction per version, newer DB read-only,
//! fixed WAL pragmas. Schema evidence is read through a raw rusqlite
//! connection, independent of Store query code.

mod common;

use std::path::Path;

use common::{TempDir, must, new_run};
use fasttest_core::RunPhase;
use fasttest_store::{Store, StoreError};

fn raw_conn(db: &Path) -> rusqlite::Connection {
    must(rusqlite::Connection::open(db), "raw open")
}

fn query_strings(conn: &rusqlite::Connection, sql: &str) -> Vec<String> {
    let mut stmt = must(conn.prepare(sql), "prepare");
    let rows = must(stmt.query_map([], |r| r.get::<_, String>(0)), "query_map");
    rows.map(|r| must(r, "row")).collect()
}

fn normalize(sql: &str) -> String {
    sql.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn table_columns(conn: &rusqlite::Connection, table: &str) -> Vec<String> {
    let mut stmt = must(
        conn.prepare(&format!("PRAGMA table_info({table})")),
        "pragma table_info",
    );
    let rows = must(
        stmt.query_map([], |r| r.get::<_, String>(1)),
        "table_info rows",
    );
    rows.map(|r| must(r, "column name")).collect()
}

#[test]
fn migration_0001_creates_exact_contract_schema() {
    let tmp = TempDir::new("schema");
    let dir = tmp.join("state");
    let store = must(Store::open_writer(&dir), "open writer");
    assert!(!store.read_only());
    drop(store);

    let db = dir.join("state.db");
    let conn = raw_conn(&db);

    let version: i64 = must(
        conn.query_row("PRAGMA user_version", [], |r| r.get(0)),
        "user_version",
    );
    assert_eq!(version, 2);

    // Exactly the §6 tables (plus SQLite internals, which STRICT
    // rowid tables do not create beyond sqlite_sequence absence:
    // INTEGER PRIMARY KEY aliases rowid, so no sequence table).
    let tables = query_strings(
        &conn,
        "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
    );
    assert_eq!(
        tables,
        vec![
            "cache_entries",
            "groups",
            "leases",
            "manifests",
            "occurrences",
            "results",
            "runs",
            "test_stats",
            "tests"
        ]
    );

    // Every table STRICT; object DDL modulo whitespace is §6.
    let objects: Vec<(String, String)> = {
        let mut stmt = must(
            conn.prepare(
                "SELECT name, sql FROM sqlite_master WHERE type IN ('table','index') \
                 AND name NOT LIKE 'sqlite_autoindex%' ORDER BY name",
            ),
            "prepare objects",
        );
        let rows = must(
            stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))),
            "objects rows",
        );
        rows.map(|r| must(r, "object row")).collect()
    };
    let expected_sql: Vec<(&str, &str)> = vec![
        (
            "runs",
            "CREATE TABLE runs(id TEXT PRIMARY KEY, scope_key TEXT NOT NULL, parent_run_id TEXT, kind TEXT NOT NULL, scope_json TEXT NOT NULL, framework TEXT NOT NULL, invocation TEXT NOT NULL, argv_json TEXT NOT NULL, cwd TEXT NOT NULL, env_fp TEXT NOT NULL, tool_versions_json TEXT, tree_hash TEXT, git_head TEXT, status TEXT NOT NULL, verdict TEXT, verified INTEGER NOT NULL DEFAULT 0, exit_code INTEGER, supervisor_pid INTEGER, started_at INTEGER NOT NULL, ended_at INTEGER, raw_bytes INTEGER, raw_pruned INTEGER NOT NULL DEFAULT 0, schema_version INTEGER NOT NULL) STRICT",
        ),
        (
            "tests",
            "CREATE TABLE tests(id INTEGER PRIMARY KEY, ecosystem TEXT NOT NULL, file TEXT NOT NULL DEFAULT '', suite TEXT NOT NULL, name TEXT NOT NULL, params TEXT NOT NULL DEFAULT '', UNIQUE(ecosystem, file, suite, name, params)) STRICT",
        ),
        (
            "results",
            "CREATE TABLE results(run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE, test_id INTEGER NOT NULL REFERENCES tests(id), attempt INTEGER NOT NULL DEFAULT 0, outcome TEXT NOT NULL, duration_ms INTEGER, PRIMARY KEY(run_id, test_id, attempt)) STRICT",
        ),
        (
            "manifests",
            "CREATE TABLE manifests(run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE, path TEXT NOT NULL, mode INTEGER NOT NULL, digest TEXT NOT NULL, PRIMARY KEY(run_id, path)) STRICT",
        ),
        (
            "groups",
            "CREATE TABLE groups(run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE, fp_strict TEXT NOT NULL, fp_stable TEXT NOT NULL, cluster TEXT NOT NULL, origin TEXT NOT NULL, kind TEXT NOT NULL, error_type TEXT, message TEXT NOT NULL, file TEXT, line INTEGER, symbol TEXT, count INTEGER NOT NULL, evidence_json TEXT NOT NULL, rank INTEGER NOT NULL, fp_inputs_json TEXT NOT NULL, snippet_json TEXT, cluster_size INTEGER NOT NULL DEFAULT 1, PRIMARY KEY(run_id, fp_strict)) STRICT",
        ),
        (
            "occurrences",
            "CREATE TABLE occurrences(run_id TEXT NOT NULL, fp_strict TEXT NOT NULL, seq INTEGER NOT NULL, test_id INTEGER, raw_stream TEXT, raw_start INTEGER, raw_end INTEGER, frames_json TEXT, PRIMARY KEY(run_id, fp_strict, seq), FOREIGN KEY(run_id, fp_strict) REFERENCES groups ON DELETE CASCADE) STRICT",
        ),
        (
            "test_stats",
            "CREATE TABLE test_stats(test_id INTEGER PRIMARY KEY REFERENCES tests(id), runs INTEGER, fails INTEGER, flips INTEGER, last_outcome TEXT, last_run_id TEXT, ewma_duration_ms REAL, flaky_score REAL) STRICT",
        ),
        (
            "leases",
            "CREATE TABLE leases(run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE, holder_pid INTEGER NOT NULL, expires_at INTEGER NOT NULL, PRIMARY KEY(run_id, holder_pid)) STRICT",
        ),
        (
            "leases_exp",
            "CREATE INDEX leases_exp ON leases(expires_at)",
        ),
        (
            "runs_scope",
            "CREATE INDEX runs_scope ON runs(scope_key, started_at DESC)",
        ),
        (
            "groups_stable",
            "CREATE INDEX groups_stable ON groups(fp_stable)",
        ),
        (
            "results_test",
            "CREATE INDEX results_test ON results(test_id, run_id)",
        ),
        (
            "cache_entries",
            "CREATE TABLE cache_entries(key TEXT PRIMARY KEY, unit TEXT NOT NULL, run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE, outcome TEXT NOT NULL, evidence TEXT NOT NULL, created_at INTEGER NOT NULL) STRICT",
        ),
        (
            "cache_entries_run",
            "CREATE INDEX cache_entries_run ON cache_entries(run_id)",
        ),
    ];
    assert_eq!(objects.len(), expected_sql.len(), "object inventory");
    for (name, sql) in &objects {
        let want = expected_sql
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, s)| *s)
            .unwrap_or_else(|| panic!("unexpected object {name}"));
        assert_eq!(normalize(sql), normalize(want), "DDL drift for {name}");
    }

    // Column inventories, exact order (§6).
    assert_eq!(
        table_columns(&conn, "runs"),
        vec![
            "id",
            "scope_key",
            "parent_run_id",
            "kind",
            "scope_json",
            "framework",
            "invocation",
            "argv_json",
            "cwd",
            "env_fp",
            "tool_versions_json",
            "tree_hash",
            "git_head",
            "status",
            "verdict",
            "verified",
            "exit_code",
            "supervisor_pid",
            "started_at",
            "ended_at",
            "raw_bytes",
            "raw_pruned",
            "schema_version"
        ]
    );
    assert_eq!(
        table_columns(&conn, "tests"),
        vec!["id", "ecosystem", "file", "suite", "name", "params"]
    );
    assert_eq!(
        table_columns(&conn, "occurrences"),
        vec![
            "run_id",
            "fp_strict",
            "seq",
            "test_id",
            "raw_stream",
            "raw_start",
            "raw_end",
            "frames_json"
        ]
    );

    // occurrences FK to groups ON DELETE CASCADE survives.
    let fk: Vec<(String, String, String)> = {
        let mut stmt = must(
            conn.prepare("PRAGMA foreign_key_list(occurrences)"),
            "fk list",
        );
        let rows = must(
            stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(6)?,
                ))
            }),
            "fk rows",
        );
        rows.map(|r| must(r, "fk row")).collect()
    };
    assert_eq!(
        fk,
        vec![
            (
                "groups".to_owned(),
                "run_id".to_owned(),
                "CASCADE".to_owned()
            ),
            (
                "groups".to_owned(),
                "fp_strict".to_owned(),
                "CASCADE".to_owned()
            )
        ]
    );
}

#[test]
fn upgrade_from_version_zero_reaches_one() {
    let tmp = TempDir::new("upgrade0");
    let dir = tmp.join("state");
    must(std::fs::create_dir_all(&dir), "mkdir");
    // A pre-0001 database file: valid SQLite, user_version 0, no tables.
    let raw = raw_conn(&dir.join("state.db"));
    must(raw.pragma_update(None, "user_version", 0), "set v0");
    drop(raw);

    let store = must(Store::open_writer(&dir), "open upgrades");
    drop(store);
    let conn = raw_conn(&dir.join("state.db"));
    let version: i64 = must(
        conn.query_row("PRAGMA user_version", [], |r| r.get(0)),
        "user_version after",
    );
    assert_eq!(version, 2);
    let tables = query_strings(
        &conn,
        "SELECT name FROM sqlite_master WHERE type='table' AND name='runs'",
    );
    assert_eq!(tables, vec!["runs"]);
}

#[test]
fn induced_migration_failure_rolls_back_whole_transaction() {
    let tmp = TempDir::new("migfail");
    let dir = tmp.join("state");
    must(std::fs::create_dir_all(&dir), "mkdir");
    let raw = raw_conn(&dir.join("state.db"));
    // Occupy the last index name so 0001 fails at its final statement;
    // tables created earlier in the same transaction must roll back.
    must(
        raw.execute("CREATE TABLE groups_stable(x INTEGER)", []),
        "seed conflict",
    );
    drop(raw);

    let err = match Store::open_writer(&dir) {
        Ok(_) => panic!("conflicting migration must fail"),
        Err(e) => e,
    };
    assert!(matches!(err, StoreError::Sqlite(_)), "got {err:?}");

    let conn = raw_conn(&dir.join("state.db"));
    let version: i64 = must(
        conn.query_row("PRAGMA user_version", [], |r| r.get(0)),
        "user_version after failure",
    );
    assert_eq!(version, 0, "failed migration must not bump user_version");
    let tables = query_strings(
        &conn,
        "SELECT name FROM sqlite_master WHERE type='table' AND name IN ('runs','tests','leases')",
    );
    assert!(tables.is_empty(), "partial migration visible: {tables:?}");
}

#[test]
fn newer_database_opens_read_only_and_is_never_downgraded() {
    let tmp = TempDir::new("newer");
    let dir = tmp.join("state");
    let store = must(Store::open_writer(&dir), "open v1");
    let run_id = must(store.begin_run(new_run()), "begin");
    drop(store);

    let raw = raw_conn(&dir.join("state.db"));
    must(raw.pragma_update(None, "user_version", 99), "set v99");
    drop(raw);

    let store = must(Store::open_writer(&dir), "open newer");
    assert!(store.read_only(), "newer DB must open read-only");
    assert_eq!(store.newer_schema_version(), Some(99));
    // Reads work.
    let phase = must(store.phase(&run_id), "phase read");
    assert_eq!(phase, RunPhase::Running);
    // Writes are rejected.
    let err = match store.begin_run(new_run()) {
        Ok(_) => panic!("write on read-only store must fail"),
        Err(e) => e,
    };
    assert!(
        matches!(err, StoreError::ReadOnly),
        "expected ReadOnly, got {err:?}"
    );
    drop(store);

    let conn = raw_conn(&dir.join("state.db"));
    let version: i64 = must(
        conn.query_row("PRAGMA user_version", [], |r| r.get(0)),
        "user_version preserved",
    );
    assert_eq!(version, 99, "newer DB downgraded");
}

#[test]
fn pragmas_are_wal_normal_busy_fk() {
    let tmp = TempDir::new("pragmas");
    let dir = tmp.join("state");
    let store = must(Store::open_writer(&dir), "open");
    assert_eq!(
        store.pragma_str("journal_mode").ok().flatten(),
        Some("wal".to_owned())
    );
    assert_eq!(store.pragma_i64("synchronous").ok().flatten(), Some(1)); // NORMAL
    assert_eq!(
        store.pragma_i64("busy_timeout").ok().flatten(),
        Some(30_000)
    );
    assert_eq!(store.pragma_i64("foreign_keys").ok().flatten(), Some(1));

    // Independent raw dump (fresh connection inherits WAL from the DB
    // header, foreign_keys is per-connection so check via store above).
    drop(store);
    let conn = raw_conn(&dir.join("state.db"));
    let mode: String = must(
        conn.query_row("PRAGMA journal_mode", [], |r| r.get(0)),
        "raw journal_mode",
    );
    assert_eq!(mode, "wal");
}

#[test]
fn deleting_a_run_cascades_groups_and_occurrences() {
    let tmp = TempDir::new("cascade");
    let dir = tmp.join("state");
    let store = must(Store::open_writer(&dir), "open");
    let run_id = must(store.begin_run(new_run()), "begin");
    must(
        store.record_groups(
            &run_id,
            &[fasttest_store::RecordGroup {
                group: common::sample_group(),
                rank: 1,
                fp_inputs: serde_json::json!({"origin": "test"}),
                snippet: None,
            }],
        ),
        "record group",
    );
    must(
        store.record_occurrences(
            &run_id,
            &[fasttest_store::OccurrenceRecord {
                fp_strict: "a".repeat(64),
                seq: 0,
                test: Some(common::sample_test_id()),
                raw_span: Some(fasttest_core::RawSpan {
                    stream: fasttest_core::RawStream::Stdout,
                    start: 0,
                    end: 10,
                }),
                frames: vec![],
            }],
        ),
        "record occurrence",
    );
    drop(store);

    let conn = raw_conn(&dir.join("state.db"));
    must(conn.pragma_update(None, "foreign_keys", "ON"), "fk on");
    must(
        conn.execute("DELETE FROM runs WHERE id = ?1", [&run_id.to_string()]),
        "delete run",
    );
    for table in ["groups", "occurrences", "results"] {
        let n: i64 = must(
            conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0)),
            "count",
        );
        assert_eq!(n, 0, "{table} rows survived run delete");
    }
}
