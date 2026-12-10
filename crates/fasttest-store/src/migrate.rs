//! Schema migrations (CONTRACTS §6, ADR-010). Forward only, one
//! transaction per version: the DDL and the `user_version` bump
//! commit together or not at all. A database newer than this binary
//! is never migrated or downgraded; it opens read-only instead.

use rusqlite::Connection;

use crate::error::Result;

/// Highest schema version this binary writes.
pub const CURRENT_USER_VERSION: i32 = 2;

/// Migration 0001: exactly the CONTRACTS §6 DDL (every table STRICT).
/// Statement order matters for foreign keys (parents first).
pub const MIGRATION_0001_SQL: &str = "\
CREATE TABLE runs(id TEXT PRIMARY KEY, scope_key TEXT NOT NULL, parent_run_id TEXT, kind TEXT NOT NULL,
  scope_json TEXT NOT NULL, framework TEXT NOT NULL, invocation TEXT NOT NULL, argv_json TEXT NOT NULL,
  cwd TEXT NOT NULL, env_fp TEXT NOT NULL, tool_versions_json TEXT, tree_hash TEXT, git_head TEXT,
  status TEXT NOT NULL, verdict TEXT, verified INTEGER NOT NULL DEFAULT 0,
  exit_code INTEGER, supervisor_pid INTEGER, started_at INTEGER NOT NULL, ended_at INTEGER,
  raw_bytes INTEGER, raw_pruned INTEGER NOT NULL DEFAULT 0, schema_version INTEGER NOT NULL) STRICT;
CREATE TABLE tests(id INTEGER PRIMARY KEY, ecosystem TEXT NOT NULL, file TEXT NOT NULL DEFAULT '',
  suite TEXT NOT NULL, name TEXT NOT NULL, params TEXT NOT NULL DEFAULT '',
  UNIQUE(ecosystem, file, suite, name, params)) STRICT;
CREATE TABLE results(run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE, test_id INTEGER NOT NULL
  REFERENCES tests(id), attempt INTEGER NOT NULL DEFAULT 0, outcome TEXT NOT NULL, duration_ms INTEGER,
  PRIMARY KEY(run_id, test_id, attempt)) STRICT;
CREATE TABLE manifests(run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE, path TEXT NOT NULL,
  mode INTEGER NOT NULL, digest TEXT NOT NULL, PRIMARY KEY(run_id, path)) STRICT;
CREATE TABLE groups(run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE, fp_strict TEXT NOT NULL,
  fp_stable TEXT NOT NULL, cluster TEXT NOT NULL, origin TEXT NOT NULL, kind TEXT NOT NULL, error_type TEXT,
  message TEXT NOT NULL, file TEXT, line INTEGER, symbol TEXT, count INTEGER NOT NULL, evidence_json TEXT NOT NULL,
  rank INTEGER NOT NULL, fp_inputs_json TEXT NOT NULL, snippet_json TEXT, cluster_size INTEGER NOT NULL DEFAULT 1,
  PRIMARY KEY(run_id, fp_strict)) STRICT;
CREATE TABLE occurrences(run_id TEXT NOT NULL, fp_strict TEXT NOT NULL, seq INTEGER NOT NULL, test_id INTEGER,
  raw_stream TEXT, raw_start INTEGER, raw_end INTEGER, frames_json TEXT,
  PRIMARY KEY(run_id, fp_strict, seq), FOREIGN KEY(run_id, fp_strict) REFERENCES groups ON DELETE CASCADE) STRICT;
CREATE TABLE test_stats(test_id INTEGER PRIMARY KEY REFERENCES tests(id), runs INTEGER, fails INTEGER,
  flips INTEGER, last_outcome TEXT, last_run_id TEXT, ewma_duration_ms REAL, flaky_score REAL) STRICT;
CREATE TABLE leases(run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE, holder_pid INTEGER NOT NULL,
  expires_at INTEGER NOT NULL, PRIMARY KEY(run_id, holder_pid)) STRICT;
CREATE INDEX leases_exp ON leases(expires_at);
CREATE INDEX runs_scope ON runs(scope_key, started_at DESC);
CREATE INDEX groups_stable ON groups(fp_stable);
CREATE INDEX results_test ON results(test_id, run_id);
";

pub const MIGRATION_0002_SQL: &str = "\
CREATE TABLE cache_entries(key TEXT PRIMARY KEY, unit TEXT NOT NULL,
  run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
  outcome TEXT NOT NULL, evidence TEXT NOT NULL, created_at INTEGER NOT NULL) STRICT;
CREATE INDEX cache_entries_run ON cache_entries(run_id);
";

/// `(target_version, sql)` pairs, ascending. Each entry applies in
/// its own transaction (ADR-010).
pub const MIGRATIONS: &[(i32, &str)] = &[(1, MIGRATION_0001_SQL), (2, MIGRATION_0002_SQL)];

/// Read `PRAGMA user_version`.
pub fn user_version(conn: &Connection) -> Result<i32> {
    Ok(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0))?)
}

/// Apply every migration above the DB's current version, one
/// transaction each. Callers gate versions above
/// [`CURRENT_USER_VERSION`] to read-only before reaching here.
pub fn migrate(conn: &mut Connection) -> Result<()> {
    let current = user_version(conn)?;
    for &(version, sql) in MIGRATIONS {
        if version > current {
            apply_one(conn, version, sql)?;
        }
    }
    Ok(())
}

fn apply_one(conn: &mut Connection, version: i32, sql: &str) -> Result<()> {
    // IMMEDIATE so concurrent openers serialize here (busy_timeout
    // bounds the wait) and the version re-read below observes a
    // migration another process just committed.
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if user_version(&tx)? >= version {
        tx.commit()?;
        return Ok(());
    }
    tx.execute_batch(sql)?;
    // user_version lives in the DB header and is transactional:
    // a failed batch above rolls the version back with the tables.
    tx.pragma_update(None, "user_version", version)?;
    tx.commit()?;
    Ok(())
}

/// True when a rusqlite error looks like a corrupt/not-a-database
/// file (as opposed to a genuine SQL programming error).
pub fn is_corruption_error(err: &rusqlite::Error) -> bool {
    use rusqlite::ffi::ErrorCode;
    match err {
        rusqlite::Error::SqliteFailure(ffi, _) => matches!(
            ffi.code,
            ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase
        ),
        rusqlite::Error::SqliteSingleThreadedMode => false,
        _ => {
            let msg = err.to_string().to_ascii_lowercase();
            msg.contains("not a database")
                || msg.contains("database disk image is malformed")
                || msg.contains("database corrupt")
        }
    }
}

/// Best-effort corruption classification for a fresh open attempt:
/// any error while reading `user_version` from an existing file
/// whose header is not SQLite's is corruption, whatever rusqlite
/// chose to report.
pub fn looks_corrupt_file(path: &std::path::Path) -> bool {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut header = [0u8; 16];
    match f.read_exact(&mut header) {
        Ok(()) => &header != b"SQLite format 3\0",
        // A file shorter than the SQLite header is not a database.
        Err(_) => std::fs::metadata(path)
            .map(|m| m.len() > 0)
            .unwrap_or(false),
    }
}
