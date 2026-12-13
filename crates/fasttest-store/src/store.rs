//! `Store`: the SQLite-backed run store (ADR-010/011, §6 DDL).
//!
//! Lifecycle contract: call [`Store::begin_run`] to insert the
//! `running` row (and create `runs/<ulid>/` with `meta.json`)
//! **before** spawning the supervisor; call
//! [`Store::complete_run`] with the `DeriveInput` when it exits.
//! The derived `(verdict, verified, exit_code)` columns are written
//! from `RunStatus::derive` inside `complete_run`; readers rebuild
//! the `RunStatus` through `derive` again (see `status` module),
//! never by deserializing one.
//!
//! Opening a writer runs abandoned recovery: stale `running` rows
//! whose supervisor pid is dead become `abandoned` (no verdict is
//! invented) and their ids are reported via [`Store::last_recovery`]
//! so the service layer can emit the `store_recovered` warning.
//! Opening a database whose `user_version` exceeds this binary
//! yields a read-only store instead of downgrading it.
//!
//! Corruption is any `SQLITE_CORRUPT`/`SQLITE_NOTADB` at open or on
//! read, plus a failed `quick_check` (a header-valid DB with torn
//! pages). A writer renames the file to `state.db.corrupt-<ts>`,
//! recreates it and rebuilds from `runs/*/meta.json`; the file is
//! never deleted and the runs stay queryable.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use fasttest_core::{
    ClusterKey, DeriveInput, DiagKind, FieldEvidence, Framework, InvocationKind, Origin, Outcome,
    RunId, RunPhase, RunStatus, Scope, ScopeKind, TestId, Verdict,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::Value;

use crate::error::{Result, StoreError};
use crate::ids::{new_run_id, parse_group_ref, validate_run_ref};
use crate::layout::{
    ResolvedStateDir, StateDirSource, check_no_symlink_components, create_empty_file_0600,
    ensure_layout, now_ms, secure_dir, tighten_file_0600, write_file_0600_atomic,
};
use crate::meta::{
    ManifestEntry, MetaGroup, MetaOccurrence, MetaStatus, OccurrenceRecord, RawLimit, RecordGroup,
    ResultRecord, RunMeta, Totals,
};
use crate::migrate::{CURRENT_USER_VERSION, is_corruption_error, looks_corrupt_file, migrate};
use crate::status::rebuild_status;

/// What `begin_run` needs before spawn. `started_at` defaults to now.
#[derive(Debug, Clone)]
pub struct NewRun {
    /// Selection scope key (ADR-009 sha256).
    pub scope_key: String,
    /// Parent run for reruns.
    pub parent_run_id: Option<RunId>,
    /// Command kind: `run` | `verify` | `rerun` | `wrap`.
    pub kind: String,
    /// Selection scope value (serialized to `scope_json`).
    pub scope: Scope,
    /// Runner framework.
    pub framework: Framework,
    /// Invocation kind.
    pub invocation: InvocationKind,
    /// Exact argv to be spawned.
    pub argv: Vec<String>,
    /// Runner working directory.
    pub cwd: PathBuf,
    /// Environment fingerprint.
    pub env_fp: String,
    /// Tool versions JSON, when captured.
    pub tool_versions: Option<Value>,
    /// Tree hash, when computed.
    pub tree_hash: Option<String>,
    /// Git HEAD, when known.
    pub git_head: Option<String>,
    /// Supervisor process id (recorded so the next start can tell a
    /// live run from an abandoned one).
    pub supervisor_pid: Option<i64>,
    /// Runs this invocation's writer open marked `abandoned` before
    /// this run began (VAL-STORE-003; persisted into `meta.json` so
    /// reconstructed envelopes carry the same `store_recovered`).
    pub recovered_runs: Vec<String>,
    /// Start epoch-ms override (tests); `None` stamps now.
    pub started_at: Option<i64>,
}

/// Terminal write for a run. The store derives the status from
/// `derive_input`; callers never supply a `RunStatus`.
#[derive(Debug, Clone)]
pub struct Completion {
    /// Sole-constructor input for `RunStatus::derive`.
    pub derive_input: DeriveInput,
    /// Outcome tallies for meta.json.
    pub totals: Option<Totals>,
    /// End epoch-ms override; `None` stamps now.
    pub ended_at: Option<i64>,
    /// Combined raw bytes, when known.
    pub raw_bytes: Option<i64>,
    /// Output-cap detail, when the supervisor's cap ended the run
    /// (additive; `None` for runs that ended on their own).
    pub raw_limit: Option<RawLimit>,
}

/// One `runs` row, typed.
#[derive(Debug, Clone, PartialEq)]
pub struct RunRow {
    /// ULID.
    pub id: RunId,
    /// Scope key.
    pub scope_key: String,
    /// Parent run.
    pub parent_run_id: Option<RunId>,
    /// Command kind.
    pub kind: String,
    /// Selection scope.
    pub scope: Scope,
    /// Framework.
    pub framework: Framework,
    /// Invocation kind.
    pub invocation: InvocationKind,
    /// Argv.
    pub argv: Vec<String>,
    /// Working directory (as stored).
    pub cwd: String,
    /// Env fingerprint.
    pub env_fp: String,
    /// Tool versions.
    pub tool_versions: Option<Value>,
    /// Tree hash.
    pub tree_hash: Option<String>,
    /// Git head.
    pub git_head: Option<String>,
    /// `running` | `done` | `abandoned`.
    pub status: String,
    /// Terminal verdict (done runs only).
    pub verdict: Option<Verdict>,
    /// V1 outcome (done runs only is meaningful).
    pub verified: bool,
    /// ADR-008 exit code (done runs only).
    pub exit_code: Option<i64>,
    /// Supervisor pid.
    pub supervisor_pid: Option<i64>,
    /// Start epoch-ms.
    pub started_at: i64,
    /// End epoch-ms.
    pub ended_at: Option<i64>,
    /// Combined raw bytes.
    pub raw_bytes: Option<i64>,
    /// Raw files pruned by GC.
    pub raw_pruned: bool,
    /// Contract schema version.
    pub schema_version: i64,
}

impl RunRow {
    /// Scope discriminator of the stored scope.
    pub fn scope_kind(&self) -> ScopeKind {
        self.scope.kind()
    }
}

/// One `groups` row, typed.
#[derive(Debug, Clone, PartialEq)]
pub struct GroupRow {
    /// Owning run.
    pub run_id: RunId,
    /// Strict fingerprint (full).
    pub fp_strict: String,
    /// Stable fingerprint (full).
    pub fp_stable: String,
    /// Cluster key.
    pub cluster: ClusterKey,
    /// Diagnostic origin.
    pub origin: Origin,
    /// Diagnostic kind.
    pub kind: DiagKind,
    /// Error type, when any.
    pub error_type: Option<String>,
    /// Representative message.
    pub message: String,
    /// Site file.
    pub file: Option<String>,
    /// Site line.
    pub line: Option<i64>,
    /// Site symbol.
    pub symbol: Option<String>,
    /// Occurrence count.
    pub count: i64,
    /// Per-field evidence.
    pub evidence: FieldEvidence,
    /// Rank in the run.
    pub rank: i64,
    /// Stored fingerprint inputs.
    pub fp_inputs: Value,
    /// Stored snippet JSON.
    pub snippet: Option<Value>,
    /// Cluster size.
    pub cluster_size: i64,
}

/// One `occurrences` row, typed.
#[derive(Debug, Clone, PartialEq)]
pub struct OccurrenceRow {
    /// Owning run.
    pub run_id: RunId,
    /// Owning group fingerprint.
    pub fp_strict: String,
    /// Sequence in group.
    pub seq: i64,
    /// Numeric test id, when the occurrence belongs to a test.
    pub test_id: Option<i64>,
    /// Raw stream name.
    pub raw_stream: Option<String>,
    /// Raw span start.
    pub raw_start: Option<i64>,
    /// Raw span end.
    pub raw_end: Option<i64>,
    /// Frames JSON (typed).
    pub frames: Vec<fasttest_core::Frame>,
}

/// One `results` row, typed (numeric test id).
#[derive(Debug, Clone, PartialEq)]
pub struct ResultRow {
    /// Owning run.
    pub run_id: RunId,
    /// Numeric test id.
    pub test_id: i64,
    /// Attempt.
    pub attempt: i64,
    /// Outcome.
    pub outcome: Outcome,
    /// Duration ms.
    pub duration_ms: Option<i64>,
}

/// Outcome of [`Store::reindex`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReindexReport {
    /// Runs rebuilt from meta.json.
    pub runs_indexed: usize,
    /// Groups rebuilt.
    pub groups_indexed: usize,
    /// Occurrences rebuilt.
    pub occurrences_indexed: usize,
    /// Results rebuilt.
    pub results_indexed: usize,
    /// Manifests rebuilt.
    pub manifests_indexed: usize,
    /// Meta files that could not be parsed (skipped, reported).
    pub skipped_metas: Vec<PathBuf>,
    /// DB renamed aside before rebuilding (corruption), when any.
    pub corrupt_backup: Option<PathBuf>,
}

const RUN_COLS: &str = "id, scope_key, parent_run_id, kind, scope_json, framework, invocation, \
    argv_json, cwd, env_fp, tool_versions_json, tree_hash, git_head, status, verdict, verified, \
    exit_code, supervisor_pid, started_at, ended_at, raw_bytes, raw_pruned, schema_version";

/// `RUN_COLS` for the history module's queries.
pub(crate) fn run_cols() -> &'static str {
    RUN_COLS
}

/// `parse_run_row` for the history module's queries.
pub(crate) fn parse_run_row_pub(row: &rusqlite::Row<'_>) -> rusqlite::Result<RunRow> {
    parse_run_row(row)
}

const MAX_ID_ATTEMPTS: u32 = 16;

/// The store handle. All methods take `&self`; the connection is
/// behind a mutex so a `Store` can be shared across service threads.
pub struct Store {
    dir: PathBuf,
    conn: Mutex<Connection>,
    read_only: bool,
    newer_schema: Option<i32>,
    corrupt_backup: Option<PathBuf>,
    recovery: Mutex<Vec<RunId>>,
}

impl Drop for Store {
    /// The last connection to close checkpoints and deletes the WAL
    /// under an EXCLUSIVE lock on state.db. With fsyncs on, a loaded
    /// disk stalls that for seconds (measured: >5 s in
    /// `jbd2_log_wait_commit`) and every reader and writer of the dir
    /// times out behind it. state.db is an index rebuilt from
    /// `runs/*/meta.json` when torn (corruption recovery, reindex),
    /// so the close checkpoint runs without fsync.
    fn drop(&mut self) {
        if self.read_only {
            return;
        }
        if let Ok(conn) = self.conn.get_mut() {
            let _ = conn.execute_batch("PRAGMA synchronous = OFF;");
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Writer,
    Reader,
}

impl Store {
    /// Open the state dir for writing: ensure layout, apply
    /// migrations, recover abandoned runs. A newer-schema DB opens
    /// read-only instead (see [`Store::read_only`]); a corrupt DB is
    /// renamed to `state.db.corrupt-<ts>` and replaced with a fresh
    /// one (see [`Store::recovered_from_corruption`]).
    pub fn open_writer(dir: &Path) -> Result<Self> {
        Self::open_inner(dir, Mode::Writer, true)
    }

    /// Open the state dir read-only. Never migrates and never runs
    /// recovery; suitable for a newer-schema DB.
    pub fn open_reader(dir: &Path) -> Result<Self> {
        Self::open_inner(dir, Mode::Reader, false)
    }

    fn open_inner(dir: &Path, mode: Mode, recover: bool) -> Result<Self> {
        Self::open_inner_opts(dir, mode, recover, true)
    }

    /// `open_inner` plus the corruption-recovery rebuild switch.
    /// `reindex` opens with `rebuild_on_recovery = false` because its
    /// own clear-and-insert pass is the rebuild.
    fn open_inner_opts(
        dir: &Path,
        mode: Mode,
        recover: bool,
        rebuild_on_recovery: bool,
    ) -> Result<Self> {
        let absolute = if dir.is_absolute() {
            dir.to_path_buf()
        } else {
            std::env::current_dir()?.join(dir)
        };
        check_no_symlink_components(absolute.parent().unwrap_or(Path::new("/")), &absolute)?;
        let resolved = ResolvedStateDir {
            root: None,
            dir: absolute.clone(),
            anchor: absolute.parent().unwrap_or(Path::new("/")).to_path_buf(),
            in_repo: absolute
                .file_name()
                .map(|n| n == ".fasttest")
                .unwrap_or(false),
            source: StateDirSource::Explicit,
        };
        ensure_layout(&resolved, None)?;

        let db_path = absolute.join("state.db");

        // Newer schema? Peek read-only first so opening never writes
        // (WAL checkpoint) into a DB this binary does not own.
        if db_path.exists() {
            match peek_user_version(&db_path) {
                Ok(version) if version > CURRENT_USER_VERSION => {
                    let conn = open_readonly(&db_path)?;
                    set_reader_pragmas(&conn)?;
                    return Ok(Self {
                        dir: absolute,
                        conn: Mutex::new(conn),
                        read_only: true,
                        newer_schema: Some(version),
                        corrupt_backup: None,
                        recovery: Mutex::new(Vec::new()),
                    });
                }
                Ok(_) => {}
                Err(e) => {
                    let corrupt = match &e {
                        StoreError::Sqlite(se) => is_corruption_error(se),
                        _ => false,
                    } || looks_corrupt_file(&db_path);
                    if corrupt && mode == Mode::Writer {
                        let backup = rename_corrupt_aside(&absolute)?;
                        let store = if rebuild_on_recovery {
                            Self::recover_corrupt_writer(&absolute, backup)?
                        } else {
                            Self::open_fresh_writer(&absolute, Some(backup))?
                        };
                        return Ok(store);
                    }
                    return Err(e);
                }
            }
        }

        match mode {
            Mode::Reader => {
                let conn = open_readonly(&db_path)?;
                set_reader_pragmas(&conn)?;
                Ok(Self {
                    dir: absolute,
                    conn: Mutex::new(conn),
                    read_only: true,
                    newer_schema: None,
                    corrupt_backup: None,
                    recovery: Mutex::new(Vec::new()),
                })
            }
            Mode::Writer => {
                // A header-valid but unreadable DB (torn pages, a
                // partial disk failure) opens fine and only fails
                // when read, so corruption must be read out before
                // this process writes into it (VAL-STORE-008). Such
                // a DB is renamed aside, recreated, and rebuilt from
                // `runs/*/meta.json` so no retained run is lost.
                let store = match Self::open_fresh_writer(&absolute, None) {
                    Ok(s) if s.read_only || s.quick_check_ok()? => s,
                    Ok(s) => {
                        drop(s);
                        let backup = rename_corrupt_aside(&absolute)?;
                        if rebuild_on_recovery {
                            Self::recover_corrupt_writer(&absolute, backup)?
                        } else {
                            Self::open_fresh_writer(&absolute, Some(backup))?
                        }
                    }
                    Err(StoreError::Sqlite(ref se))
                        if (is_corruption_error(se) || looks_corrupt_file(&db_path))
                            && db_path.exists() =>
                    {
                        let backup = rename_corrupt_aside(&absolute)?;
                        Self::recover_corrupt_writer(&absolute, backup)?
                    }
                    Err(e) => return Err(e),
                };
                if recover && !store.read_only {
                    let recovered = store.recover_abandoned()?;
                    *store.recovery.lock().map_err(|_| StoreError::Invariant {
                        message: "store lock poisoned".to_owned(),
                    })? = recovered;
                }
                Ok(store)
            }
        }
    }

    fn open_fresh_writer(dir: &Path, corrupt_backup: Option<PathBuf>) -> Result<Self> {
        let db_path = dir.join("state.db");
        tighten_file_0600(&db_path)?;
        let mut conn = Connection::open(&db_path)?;
        set_writer_pragmas(&conn)?;
        migrate(&mut conn)?;
        tighten_db_files(dir);
        // A fresh DB can still peek as newer if a race recreated it;
        // migrate() is a no-op above CURRENT, so re-check cheaply.
        let version = crate::migrate::user_version(&conn)?;
        let newer = if version > CURRENT_USER_VERSION {
            Some(version)
        } else {
            None
        };
        Ok(Self {
            dir: dir.to_path_buf(),
            conn: Mutex::new(conn),
            read_only: newer.is_some(),
            newer_schema: newer,
            corrupt_backup,
            recovery: Mutex::new(Vec::new()),
        })
    }

    /// Replace a DB already renamed aside with a fresh one rebuilt
    /// from `runs/*/meta.json` (VAL-STORE-008). A writer that finds
    /// mid-file corruption must not silently start over: the runs
    /// were recorded, so their queries come back with the fresh DB.
    /// A meta that fails to parse/verify is skipped, never dropped
    /// from disk.
    fn recover_corrupt_writer(dir: &Path, backup: PathBuf) -> Result<Self> {
        let store = Self::open_fresh_writer(dir, Some(backup))?;
        store.rebuild_from_metas()?;
        Ok(store)
    }

    /// Read every `runs/*/meta.json` and (re)insert it. Used by
    /// `reindex` and by corruption recovery. Returns the counts and
    /// the metas that were skipped (schema/invariant violations).
    fn rebuild_from_metas(&self) -> Result<ReindexReport> {
        self.ensure_writable()?;
        let runs_dir = self.dir.join("runs");
        let mut meta_paths: Vec<PathBuf> = Vec::new();
        if runs_dir.is_dir() {
            let entries = std::fs::read_dir(&runs_dir)?;
            for entry in entries {
                let entry = entry?;
                let meta_path = entry.path().join("meta.json");
                if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) && meta_path.is_file() {
                    meta_paths.push(meta_path);
                }
            }
        }
        meta_paths.sort();
        let mut metas: Vec<RunMeta> = Vec::new();
        let mut skipped: Vec<PathBuf> = Vec::new();
        for path in &meta_paths {
            let parsed = std::fs::read(path)
                .ok()
                .and_then(|bytes| RunMeta::from_json(&bytes).ok());
            match parsed {
                Some(meta) => match meta.check_done_triple() {
                    Ok(()) => metas.push(meta),
                    Err(_) => skipped.push(path.clone()),
                },
                None => skipped.push(path.clone()),
            }
        }
        metas.sort_by(|a, b| a.run_id.as_str().cmp(b.run_id.as_str()));
        let mut report = ReindexReport {
            skipped_metas: skipped,
            ..ReindexReport::default()
        };
        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for table in [
            "occurrences",
            "groups",
            "results",
            "manifests",
            "leases",
            "test_stats",
            "tests",
            "runs",
        ] {
            tx.execute(&format!("DELETE FROM {table}"), [])?;
        }
        insert_metas(&tx, &metas, &mut report)?;
        recompute_test_stats(&tx)?;
        tx.commit()?;
        drop(conn);
        tighten_db_files(&self.dir);
        Ok(report)
    }

    /// `PRAGMA quick_check` over the open connection. Cheap (it does
    /// not verify indexes like `integrity_check`) and the probe that
    /// turns a header-valid but root-page-corrupt DB into a
    /// corruption event instead of a later first-write failure.
    ///
    /// A busy/locked database is *inconclusive*, not corrupt: the
    /// probe retries within `busy_timeout` and then reports "ok"
    /// rather than renaming a DB another process is using (a later
    /// open, when the lock is gone, still detects the corruption).
    fn quick_check_ok(&self) -> Result<bool> {
        use rusqlite::ffi::ErrorCode;
        let conn = self.lock()?;
        for attempt in 0..3 {
            match conn.query_row("PRAGMA quick_check(1)", [], |r| r.get::<_, String>(0)) {
                Ok(value) => return Ok(value == "ok"),
                Err(rusqlite::Error::SqliteFailure(ffi, _))
                    if matches!(
                        ffi.code,
                        ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked
                    ) =>
                {
                    if attempt < 2 {
                        std::thread::sleep(std::time::Duration::from_millis(50));
                        continue;
                    }
                    // Still locked: do not treat contention as
                    // corruption, and do not fail an open that used
                    // to succeed. The write path reports real
                    // breakage.
                    return Ok(true);
                }
                Err(e) if is_corruption_error(&e) => return Ok(false),
                Err(e) => return Err(StoreError::Sqlite(e)),
            }
        }
        Ok(true)
    }

    /// State dir backing this store.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// True when opened read-only (newer schema, or `open_reader`).
    pub fn read_only(&self) -> bool {
        self.read_only
    }

    /// The DB's `user_version` when newer than this binary.
    pub fn newer_schema_version(&self) -> Option<i32> {
        self.newer_schema
    }

    /// Path the corrupt DB was renamed to at open, when any.
    pub fn recovered_from_corruption(&self) -> Option<&Path> {
        self.corrupt_backup.as_deref()
    }

    /// Runs marked `abandoned` by recovery at open (the service
    /// turns a non-empty list into a `store_recovered` warning).
    pub fn last_recovery(&self) -> Vec<RunId> {
        self.recovery.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub(crate) fn ensure_writable(&self) -> Result<()> {
        if self.read_only {
            Err(StoreError::ReadOnly)
        } else {
            Ok(())
        }
    }

    pub(crate) fn lock(&self) -> Result<MutexGuard<'_, Connection>> {
        self.conn.lock().map_err(|_| StoreError::Invariant {
            message: "store lock poisoned".to_owned(),
        })
    }

    /// `PRAGMA journal_mode` and kin as a string, for doctor/tests.
    pub fn pragma_str(&self, name: &str) -> Result<Option<String>> {
        check_pragma_name(name)?;
        let conn = self.lock()?;
        let value: Option<String> = conn
            .query_row(&format!("PRAGMA {name}"), [], |r| r.get(0))
            .optional()?;
        Ok(value)
    }

    /// Integer pragma value, for doctor/tests.
    pub fn pragma_i64(&self, name: &str) -> Result<Option<i64>> {
        check_pragma_name(name)?;
        let conn = self.lock()?;
        let value: Option<i64> = conn
            .query_row(&format!("PRAGMA {name}"), [], |r| r.get(0))
            .optional()?;
        Ok(value)
    }

    /// `PRAGMA integrity_check` passes.
    pub fn check_integrity(&self) -> Result<bool> {
        let conn = self.lock()?;
        let value: String = conn.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
        Ok(value == "ok")
    }

    // -- lifecycle -------------------------------------------------

    /// Insert the `running` row and create `runs/<ulid>/` **before**
    /// spawn. Mints a ULID with retry on UNIQUE collision.
    pub fn begin_run(&self, new_run: NewRun) -> Result<RunId> {
        self.ensure_writable()?;
        for _ in 0..MAX_ID_ATTEMPTS {
            let id = new_run_id();
            match self.insert_run(&id, &new_run) {
                Ok(()) => return Ok(id),
                Err(StoreError::Sqlite(ref e)) if is_constraint_violation(e) => continue,
                Err(e) => return Err(e),
            }
        }
        Err(StoreError::RunIdCollision {
            attempts: MAX_ID_ATTEMPTS,
        })
    }

    /// `begin_run` with a caller-chosen id (tests, deterministic
    /// seeding). A duplicate id is a UNIQUE constraint error.
    pub fn begin_run_with_id(&self, id: &RunId, new_run: NewRun) -> Result<RunId> {
        self.ensure_writable()?;
        self.insert_run(id, &new_run)?;
        Ok(id.clone())
    }

    fn insert_run(&self, id: &RunId, new_run: &NewRun) -> Result<()> {
        let meta = RunMeta {
            schema_version: fasttest_core::SCHEMA_VERSION,
            run_id: id.clone(),
            scope_key: new_run.scope_key.clone(),
            parent_run_id: new_run.parent_run_id.clone(),
            kind: new_run.kind.clone(),
            scope: new_run.scope.clone(),
            framework: new_run.framework,
            invocation: new_run.invocation,
            argv: new_run.argv.clone(),
            cwd: new_run.cwd.to_string_lossy().into_owned(),
            env_fp: new_run.env_fp.clone(),
            tool_versions: new_run.tool_versions.clone(),
            tree_hash: new_run.tree_hash.clone(),
            git_head: new_run.git_head.clone(),
            supervisor_pid: new_run.supervisor_pid,
            recovered_runs: new_run.recovered_runs.clone(),
            started_at: new_run.started_at.unwrap_or_else(now_ms),
            ended_at: None,
            raw_bytes: None,
            raw_limit: None,
            status: MetaStatus::Running,
            totals: None,
            tests: Vec::new(),
            groups: Vec::new(),
            occurrences: Vec::new(),
            manifests: Vec::new(),
        };
        {
            let mut conn = self.lock()?;
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            insert_run_row(&tx, &meta)?;
            tx.commit()?;
        }
        // Row exists; now the run dir. On failure, remove the row so
        // a failed begin leaves no half-started run.
        match self.create_run_dir(id, &meta) {
            Ok(()) => Ok(()),
            Err(e) => {
                if let Ok(conn) = self.conn.lock() {
                    let _ = conn.execute("DELETE FROM runs WHERE id = ?1", params![id.as_str()]);
                }
                Err(e)
            }
        }
    }

    fn create_run_dir(&self, id: &RunId, meta: &RunMeta) -> Result<()> {
        let run_dir = self.dir.join("runs").join(id.as_str());
        secure_dir(&run_dir)?;
        secure_dir(&run_dir.join("artifacts"))?;
        create_empty_file_0600(&run_dir.join("stdout"))?;
        create_empty_file_0600(&run_dir.join("stderr"))?;
        create_empty_file_0600(&run_dir.join("events.jsonl"))?;
        write_file_0600_atomic(&run_dir.join("meta.json"), &meta.to_json()?)?;
        Ok(())
    }

    /// Finalize a running run: derive the status, persist its
    /// columns and the meta `Done` record, return the status.
    pub fn complete_run(&self, id: &RunId, completion: Completion) -> Result<RunStatus> {
        self.ensure_writable()?;
        let mut meta = self.load_meta(id)?.ok_or_else(|| StoreError::RunNotFound {
            reference: id.as_str().to_owned(),
        })?;
        // The derive input's scope must be the scope the run was
        // begun with; otherwise the stored scope_json and the
        // rebuilt status would disagree about the run's scope.
        if completion.derive_input.scope_kind != meta.scope.kind() {
            return Err(StoreError::Invariant {
                message: format!(
                    "run {id} began with scope {:?} but completion derives for {:?}",
                    meta.scope.kind(),
                    completion.derive_input.scope_kind
                ),
            });
        }
        let derived = RunStatus::derive(completion.derive_input.clone());
        let ended_at = completion.ended_at.unwrap_or_else(now_ms);
        {
            let mut conn = self.lock()?;
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let updated = tx.execute(
                "UPDATE runs SET status = 'done', verdict = ?2, verified = ?3, \
                 exit_code = ?4, ended_at = ?5, raw_bytes = ?6 \
                 WHERE id = ?1 AND status = 'running'",
                params![
                    id.as_str(),
                    enum_str(&derived.verdict()),
                    i64::from(derived.verified()),
                    i64::from(derived.exit_code()),
                    ended_at,
                    completion.raw_bytes,
                ],
            )?;
            if updated == 0 {
                let exists: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM runs WHERE id = ?1)",
                    params![id.as_str()],
                    |r| r.get(0),
                )?;
                return Err(if exists {
                    StoreError::Invariant {
                        message: format!("run {id} is not running; cannot complete it twice"),
                    }
                } else {
                    StoreError::RunNotFound {
                        reference: id.as_str().to_owned(),
                    }
                });
            }
            // The run is `done` now: refresh history stats for its
            // tests (the record-time refresh could not yet count
            // this run's observations). Same transaction, so the
            // status flip and the stats commit together.
            crate::history::refresh_test_stats_at_completion(&tx, id.as_str())?;
            tx.commit()?;
        }
        meta.status = MetaStatus::Done {
            derive_input: completion.derive_input,
            verdict: derived.verdict(),
            verified: derived.verified(),
            exit_code: derived.exit_code(),
        };
        meta.totals = completion.totals;
        meta.ended_at = Some(ended_at);
        if completion.raw_bytes.is_some() {
            meta.raw_bytes = completion.raw_bytes;
        }
        if completion.raw_limit.is_some() {
            meta.raw_limit = completion.raw_limit;
        }
        self.save_meta(&meta)?;
        tighten_db_files(&self.dir);
        Ok(derived)
    }

    /// Mark stale `running` runs (supervisor pid dead, or none
    /// recorded) `abandoned`. Returns the abandoned ids in row
    /// order. Live-supervisor runs are untouched.
    pub fn recover_abandoned(&self) -> Result<Vec<RunId>> {
        self.ensure_writable()?;
        let stale: Vec<RunId> = {
            let conn = self.lock()?;
            let mut stmt = conn.prepare(
                "SELECT id, supervisor_pid FROM runs WHERE status = 'running' ORDER BY started_at, id",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (id, pid) = row?;
                let dead = match pid {
                    Some(pid) => !pid_alive(pid),
                    // No pid was ever recorded: the inserting
                    // process died before spawn could be marked.
                    None => true,
                };
                if dead {
                    out.push(RunId::new(id));
                }
            }
            out
        };
        if stale.is_empty() {
            return Ok(stale);
        }
        let now = now_ms();
        {
            let mut conn = self.lock()?;
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            for id in &stale {
                tx.execute(
                    "UPDATE runs SET status = 'abandoned', ended_at = ?2 \
                     WHERE id = ?1 AND status = 'running'",
                    params![id.as_str(), now],
                )?;
            }
            tx.commit()?;
        }
        for id in &stale {
            if let Some(mut meta) = self.load_meta(id)?
                && matches!(meta.status, MetaStatus::Running)
            {
                meta.status = MetaStatus::Abandoned;
                meta.ended_at = Some(now);
                self.save_meta(&meta)?;
            }
        }
        Ok(stale)
    }

    /// Lifecycle phase of a run. Running runs carry no verdict;
    /// done runs rebuild their `RunStatus` via `derive` from the
    /// stored columns.
    pub fn phase(&self, id: &RunId) -> Result<RunPhase> {
        let row = self.run_row(id)?.ok_or_else(|| StoreError::RunNotFound {
            reference: id.as_str().to_owned(),
        })?;
        match row.status.as_str() {
            "running" => Ok(RunPhase::Running),
            "abandoned" => Ok(RunPhase::Abandoned),
            "done" => {
                let verdict = row.verdict.ok_or_else(|| StoreError::Invariant {
                    message: format!("done run {id} has no verdict column"),
                })?;
                let exit = row.exit_code.ok_or_else(|| StoreError::Invariant {
                    message: format!("done run {id} has no exit_code column"),
                })?;
                let exit_u8 = u8::try_from(exit).map_err(|_| StoreError::Invariant {
                    message: format!("done run {id} exit_code {exit} out of range"),
                })?;
                Ok(RunPhase::Done(rebuild_status(
                    verdict,
                    row.verified,
                    exit_u8,
                    row.scope_kind(),
                )?))
            }
            other => Err(StoreError::Invariant {
                message: format!("run {id} has unknown status {other:?}"),
            }),
        }
    }

    // -- recording ---------------------------------------------------

    /// Upsert test identities + results for a run (DB and meta).
    /// Refreshes `test_stats` for the affected tests (ADR-011
    /// history semantics in `history.rs`): the folded base is
    /// snapshotted before the insert so cumulative counters
    /// survive later results folding.
    pub fn record_results(&self, id: &RunId, records: &[ResultRecord]) -> Result<()> {
        self.ensure_writable()?;
        let mut meta = self.require_meta(id)?;
        let run_is_done = matches!(meta.status, MetaStatus::Done { .. });
        {
            let mut conn = self.lock()?;
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let mut resolved: Vec<(i64, &ResultRecord)> = Vec::with_capacity(records.len());
            for record in records {
                let test_id = upsert_test(&tx, &record.test)?;
                resolved.push((test_id, record));
            }
            let (affected, bases) = if run_is_done {
                let mut seen = std::collections::HashSet::with_capacity(resolved.len());
                let mut affected: Vec<i64> = Vec::with_capacity(resolved.len());
                for (test_id, _) in &resolved {
                    if seen.insert(*test_id) {
                        affected.push(*test_id);
                    }
                }
                let mut bases = std::collections::HashMap::with_capacity(affected.len());
                for &tid in &affected {
                    bases.insert(tid, crate::history::stats_base(&tx, tid)?);
                }
                (affected, bases)
            } else {
                (Vec::new(), std::collections::HashMap::new())
            };
            {
                let mut stmt = tx.prepare_cached(
                    "INSERT INTO results(run_id, test_id, attempt, outcome, duration_ms) \
                     VALUES(?1, ?2, ?3, ?4, ?5) \
                     ON CONFLICT(run_id, test_id, attempt) DO UPDATE SET \
                     outcome = excluded.outcome, duration_ms = excluded.duration_ms",
                )?;
                for (test_id, record) in &resolved {
                    stmt.execute(params![
                        id.as_str(),
                        test_id,
                        record.attempt,
                        enum_str(&record.outcome),
                        record.duration_ms,
                    ])?;
                }
            }
            if run_is_done {
                crate::history::refresh_test_stats(&tx, &affected, &bases)?;
            }
            tx.commit()?;
        }
        if meta.tests.is_empty() {
            meta.tests.extend_from_slice(records);
        } else {
            let mut idx_map: std::collections::HashMap<(TestId, i64), usize> = meta
                .tests
                .iter()
                .enumerate()
                .map(|(i, r)| ((r.test.clone(), r.attempt), i))
                .collect();
            for record in records {
                if let Some(&idx) = idx_map.get(&(record.test.clone(), record.attempt)) {
                    meta.tests[idx] = record.clone();
                } else {
                    let idx = meta.tests.len();
                    idx_map.insert((record.test.clone(), record.attempt), idx);
                    meta.tests.push(record.clone());
                }
            }
        }
        self.save_meta(&meta)
    }

    /// Upsert groups for a run (DB and meta).
    pub fn record_groups(&self, id: &RunId, groups: &[RecordGroup]) -> Result<()> {
        self.ensure_writable()?;
        let mut meta = self.require_meta(id)?;
        let meta_groups: Vec<MetaGroup> = groups
            .iter()
            .map(|g| MetaGroup {
                group: g.group.clone(),
                rank: g.rank,
                fp_inputs: g.fp_inputs.clone(),
                snippet: g.snippet.clone(),
            })
            .collect();
        {
            let mut conn = self.lock()?;
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            for group in &meta_groups {
                insert_group(&tx, id, group)?;
            }
            tx.commit()?;
        }
        for group in meta_groups {
            match meta
                .groups
                .iter_mut()
                .find(|g| g.group.fp_strict == group.group.fp_strict)
            {
                Some(existing) => *existing = group,
                None => meta.groups.push(group),
            }
        }
        self.save_meta(&meta)
    }

    /// Upsert occurrences for a run (DB and meta). The owning group
    /// row must exist (foreign key).
    pub fn record_occurrences(&self, id: &RunId, occurrences: &[OccurrenceRecord]) -> Result<()> {
        self.ensure_writable()?;
        let mut meta = self.require_meta(id)?;
        let meta_occs: Vec<MetaOccurrence> = occurrences
            .iter()
            .map(|o| MetaOccurrence {
                fp_strict: o.fp_strict.clone(),
                seq: o.seq,
                test: o.test.clone(),
                raw_span: o.raw_span,
                frames: o.frames.clone(),
            })
            .collect();
        {
            let mut conn = self.lock()?;
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            for occ in &meta_occs {
                insert_occurrence(&tx, id, occ)?;
            }
            tx.commit()?;
        }
        for occ in meta_occs {
            match meta
                .occurrences
                .iter_mut()
                .find(|o| o.fp_strict == occ.fp_strict && o.seq == occ.seq)
            {
                Some(existing) => *existing = occ,
                None => meta.occurrences.push(occ),
            }
        }
        self.save_meta(&meta)
    }

    /// Upsert tree-manifest entries for a run (DB and meta).
    pub fn record_manifest(&self, id: &RunId, entries: &[ManifestEntry]) -> Result<()> {
        self.ensure_writable()?;
        let mut meta = self.require_meta(id)?;
        {
            let mut conn = self.lock()?;
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            for entry in entries {
                insert_manifest(&tx, id, entry)?;
            }
            tx.commit()?;
        }
        for entry in entries {
            match meta.manifests.iter_mut().find(|e| e.path == entry.path) {
                Some(existing) => *existing = entry.clone(),
                None => meta.manifests.push(entry.clone()),
            }
        }
        self.save_meta(&meta)
    }

    // -- queries -----------------------------------------------------

    /// One run row, typed, when present.
    pub fn run_row(&self, id: &RunId) -> Result<Option<RunRow>> {
        let conn = self.lock()?;
        let row = conn
            .query_row(
                &format!("SELECT {RUN_COLS} FROM runs WHERE id = ?1"),
                params![id.as_str()],
                parse_run_row,
            )
            .optional()?;
        Ok(row)
    }

    /// Resolve `last` or a unique prefix (>= 6 chars) to a run id.
    pub fn resolve_run_ref(&self, reference: &str) -> Result<RunId> {
        validate_run_ref(reference)?;
        if reference == "last" {
            return self.last_run_id()?.ok_or_else(|| StoreError::RunNotFound {
                reference: reference.to_owned(),
            });
        }
        let conn = self.lock()?;
        let mut stmt =
            conn.prepare("SELECT id FROM runs WHERE substr(id, 1, ?1) = ?2 ORDER BY id")?;
        let rows = stmt.query_map(
            params![
                i64::try_from(reference.len()).unwrap_or(i64::MAX),
                reference
            ],
            |r| r.get::<_, String>(0),
        )?;
        let mut found: Vec<RunId> = Vec::new();
        for row in rows {
            found.push(RunId::new(row?));
            if found.len() > 1 {
                break;
            }
        }
        match found.len() {
            0 => Err(StoreError::RunNotFound {
                reference: reference.to_owned(),
            }),
            1 => Ok(found.remove(0)),
            n => Err(StoreError::AmbiguousRunRef {
                reference: reference.to_owned(),
                matches: n,
            }),
        }
    }

    /// Most recently started run (the `last` reference).
    pub fn last_run_id(&self) -> Result<Option<RunId>> {
        let conn = self.lock()?;
        let id: Option<String> = conn
            .query_row(
                "SELECT id FROM runs ORDER BY started_at DESC, id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        Ok(id.map(RunId::new))
    }

    /// Resolve `<run_prefix>:<fp12>` to `(run_id, full fp_strict)`.
    /// Stable while the run is retained: the full fingerprint
    /// comes from the stored group row.
    pub fn resolve_group_ref(&self, reference: &str) -> Result<(RunId, String)> {
        let parsed = parse_group_ref(reference)?;
        let run_id = self.resolve_run_ref(&parsed.run_prefix)?;
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT fp_strict FROM groups WHERE run_id = ?1 \
             AND substr(lower(fp_strict), 1, 12) = ?2 ORDER BY fp_strict",
        )?;
        let rows = stmt.query_map(params![run_id.as_str(), parsed.fp12], |r| {
            r.get::<_, String>(0)
        })?;
        let mut found: Vec<String> = Vec::new();
        for row in rows {
            found.push(row?);
            if found.len() > 1 {
                break;
            }
        }
        match found.len() {
            0 => Err(StoreError::GroupNotFound {
                reference: reference.to_owned(),
            }),
            1 => Ok((run_id, found.remove(0))),
            n => Err(StoreError::AmbiguousGroupRef {
                reference: reference.to_owned(),
                matches: n,
            }),
        }
    }

    /// Groups of a run, in rank order.
    pub fn groups(&self, id: &RunId) -> Result<Vec<GroupRow>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT run_id, fp_strict, fp_stable, cluster, origin, kind, error_type, \
             message, file, line, symbol, count, evidence_json, rank, fp_inputs_json, \
             snippet_json, cluster_size FROM groups WHERE run_id = ?1 \
             ORDER BY rank ASC, fp_strict ASC",
        )?;
        let rows = stmt.query_map(params![id.as_str()], parse_group_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Occurrences of one group, in sequence order.
    pub fn occurrences(&self, id: &RunId, fp_strict: &str) -> Result<Vec<OccurrenceRow>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT run_id, fp_strict, seq, test_id, raw_stream, raw_start, raw_end, \
             frames_json FROM occurrences WHERE run_id = ?1 AND fp_strict = ?2 ORDER BY seq ASC",
        )?;
        let rows = stmt.query_map(params![id.as_str(), fp_strict], |r| {
            let frames_json: Option<String> = r.get(7)?;
            let frames = match &frames_json {
                Some(s) => serde_json::from_str(s).map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        7,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    )
                })?,
                None => Vec::new(),
            };
            Ok(OccurrenceRow {
                run_id: RunId::new(r.get::<_, String>(0)?),
                fp_strict: r.get(1)?,
                seq: r.get(2)?,
                test_id: r.get(3)?,
                raw_stream: r.get(4)?,
                raw_start: r.get(5)?,
                raw_end: r.get(6)?,
                frames,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Results of a run, ordered by test id then attempt.
    pub fn results(&self, id: &RunId) -> Result<Vec<ResultRow>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT run_id, test_id, attempt, outcome, duration_ms FROM results \
             WHERE run_id = ?1 ORDER BY test_id ASC, attempt ASC",
        )?;
        let rows = stmt.query_map(params![id.as_str()], |r| {
            Ok(ResultRow {
                run_id: RunId::new(r.get::<_, String>(0)?),
                test_id: r.get(1)?,
                attempt: r.get(2)?,
                outcome: parse_enum(&r.get::<_, String>(3)?).map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        3,
                        rusqlite::types::Type::Text,
                        Box::new(std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            e.to_string(),
                        )),
                    )
                })?,
                duration_ms: r.get(4)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Parsed `meta.json` for a run, when present. A `Done` meta's
    /// stored triple is cross-checked against `derive` on load.
    pub fn meta(&self, id: &RunId) -> Result<Option<RunMeta>> {
        self.load_meta(id)
    }

    fn load_meta(&self, id: &RunId) -> Result<Option<RunMeta>> {
        let path = self.dir.join("runs").join(id.as_str()).join("meta.json");
        match std::fs::read(&path) {
            Ok(bytes) => {
                let meta = RunMeta::from_json(&bytes)?;
                meta.check_done_triple()?;
                Ok(Some(meta))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn require_meta(&self, id: &RunId) -> Result<RunMeta> {
        self.load_meta(id)?.ok_or_else(|| StoreError::RunNotFound {
            reference: id.as_str().to_owned(),
        })
    }

    fn save_meta(&self, meta: &RunMeta) -> Result<()> {
        let path = self
            .dir
            .join("runs")
            .join(meta.run_id.as_str())
            .join("meta.json");
        write_file_0600_atomic(&path, &meta.to_json()?)
    }

    // -- leases ------------------------------------------------------

    /// Acquire/refresh a reader lease (expires epoch-ms).
    pub fn acquire_lease(&self, id: &RunId, holder_pid: i64, expires_at: i64) -> Result<()> {
        self.ensure_writable()?;
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO leases(run_id, holder_pid, expires_at) VALUES(?1, ?2, ?3) \
             ON CONFLICT(run_id, holder_pid) DO UPDATE SET expires_at = excluded.expires_at",
            params![id.as_str(), holder_pid, expires_at],
        )?;
        Ok(())
    }

    /// Drop a reader lease.
    pub fn release_lease(&self, id: &RunId, holder_pid: i64) -> Result<()> {
        self.ensure_writable()?;
        let conn = self.lock()?;
        conn.execute(
            "DELETE FROM leases WHERE run_id = ?1 AND holder_pid = ?2",
            params![id.as_str(), holder_pid],
        )?;
        Ok(())
    }

    /// Holder pids with unexpired leases on a run.
    pub fn active_leases(&self, id: &RunId, now_ms: i64) -> Result<Vec<i64>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT holder_pid FROM leases WHERE run_id = ?1 AND expires_at > ?2 ORDER BY holder_pid",
        )?;
        let rows = stmt.query_map(params![id.as_str(), now_ms], |r| r.get::<_, i64>(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Delete expired leases; returns how many.
    pub fn prune_expired_leases(&self, now_ms: i64) -> Result<usize> {
        self.ensure_writable()?;
        let conn = self.lock()?;
        let n = conn.execute("DELETE FROM leases WHERE expires_at <= ?1", params![now_ms])?;
        Ok(n)
    }

    // -- reindex -----------------------------------------------------

    /// Rebuild the DB from `runs/*/meta.json` alone (ADR-010/011):
    /// a corrupt `state.db` is renamed aside first (never deleted),
    /// all tables are cleared in one transaction, and every parsed
    /// meta re-inserts its run/tests/results/groups/occurrences/
    /// manifests. `test_stats` counts/flips/last-* are recomputed
    /// from the rebuilt results (EWMA/flaky columns are left NULL
    /// for the history layer, P6, which owns their semantics).
    /// Raw files are never read or written.
    pub fn reindex(dir: &Path) -> Result<ReindexReport> {
        // `rebuild_on_recovery = false`: a corrupt DB is renamed
        // aside and recreated here, and this call's clear-and-insert
        // pass below is the rebuild (`recover_corrupt_writer` would
        // rebuild twice). Mid-file corruption reaches this path too
        // because open probes `quick_check` before returning.
        let store = Self::open_inner_opts(dir, Mode::Writer, false, false)?;
        let report_backup = store.corrupt_backup.clone();
        let mut report = store.rebuild_from_metas()?;
        report.corrupt_backup = report_backup;
        Ok(report)
    }
}

/// Insert every parsed meta in one transaction (the shared `reindex`
/// / corruption-recovery rebuild body). `report` accumulates counts.
fn insert_metas(
    tx: &rusqlite::Transaction<'_>,
    metas: &[RunMeta],
    report: &mut ReindexReport,
) -> Result<()> {
    for meta in metas {
        insert_run_row(tx, meta)?;
        report.runs_indexed += 1;
        for record in &meta.tests {
            let test_id = upsert_test(tx, &record.test)?;
            tx.execute(
                "INSERT INTO results(run_id, test_id, attempt, outcome, duration_ms) \
                 VALUES(?1, ?2, ?3, ?4, ?5)",
                params![
                    meta.run_id.as_str(),
                    test_id,
                    record.attempt,
                    enum_str(&record.outcome),
                    record.duration_ms,
                ],
            )?;
            report.results_indexed += 1;
        }
        for group in &meta.groups {
            insert_group(tx, &meta.run_id, group)?;
            report.groups_indexed += 1;
        }
        for occ in &meta.occurrences {
            insert_occurrence(tx, &meta.run_id, occ)?;
            report.occurrences_indexed += 1;
        }
        for entry in &meta.manifests {
            insert_manifest(tx, &meta.run_id, entry)?;
            report.manifests_indexed += 1;
        }
    }
    Ok(())
}

fn check_pragma_name(name: &str) -> Result<()> {
    if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        Ok(())
    } else {
        Err(StoreError::Invariant {
            message: format!("invalid pragma name {name:?}"),
        })
    }
}

fn open_readonly(db_path: &Path) -> Result<Connection> {
    let conn = Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    // Before the first read: peek_user_version's fallback reads
    // through this connection while a writer may hold the DB.
    conn.busy_timeout(std::time::Duration::from_millis(BUSY_TIMEOUT_MS))?;
    Ok(conn)
}

fn peek_user_version(db_path: &Path) -> Result<i32> {
    // Fast path: read the 4-byte big-endian user_version directly from
    // offset 60..64 of the 100-byte SQLite3 header (avoids opening a
    // second SQLite connection on every store open). Fall back to
    // SQLite on short/non-SQLite files so corruption handling is exact.
    if let Ok(mut f) = std::fs::File::open(db_path) {
        use std::io::Read;
        let mut hdr = [0u8; 100];
        if f.read_exact(&mut hdr).is_ok() && &hdr[0..16] == b"SQLite format 3\0" {
            let v = i32::from_be_bytes([hdr[60], hdr[61], hdr[62], hdr[63]]);
            return Ok(v);
        }
    }
    let conn = open_readonly(db_path)?;
    retry_busy(|| crate::migrate::user_version(&conn))
}

/// Retry `f` while SQLite reports BUSY/LOCKED, for up to the busy
/// timeout. Opening a DB that another process is creating (first
/// write, WAL switch, WAL-index init) returns SQLITE_BUSY without
/// calling the busy handler, so `busy_timeout` alone does not cover
/// the opener's first statements.
/// SQLite busy wait (ADR-032): fsync stalls on a saturated disk were
/// measured above 5 s, so the wait outlasts them; uncontended opens
/// never wait.
const BUSY_TIMEOUT_MS: u64 = 30_000;

fn retry_busy<T>(mut f: impl FnMut() -> Result<T>) -> Result<T> {
    use rusqlite::ffi::ErrorCode;
    let give_up = std::time::Instant::now() + std::time::Duration::from_millis(BUSY_TIMEOUT_MS);
    loop {
        match f() {
            Err(StoreError::Sqlite(rusqlite::Error::SqliteFailure(ffi, _)))
                if matches!(
                    ffi.code,
                    ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked
                ) && std::time::Instant::now() < give_up =>
            {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            other => return other,
        }
    }
}

fn set_writer_pragmas(conn: &Connection) -> Result<()> {
    // busy_timeout first: a concurrent opener may already hold a
    // write transaction (migration), and journal_mode needs it.
    conn.busy_timeout(std::time::Duration::from_millis(BUSY_TIMEOUT_MS))?;
    let mode: String = retry_busy(|| Ok(conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?))?;
    if !mode.eq_ignore_ascii_case("wal") {
        // Same stall as the close checkpoint (see `Drop for Store`):
        // switching a rollback-mode DB to
        // WAL is a rollback commit (journal + db + dir fsync) under
        // EXCLUSIVE. Nothing durable exists yet (migrations run
        // after, in WAL), and a torn header reads as corruption and
        // is rebuilt from runs/*/meta.json, so skip those fsyncs.
        conn.execute_batch("PRAGMA synchronous = OFF;")?;
        let _: String =
            retry_busy(|| Ok(conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?))?;
    }
    conn.execute_batch(
        "PRAGMA synchronous = NORMAL;\
         PRAGMA foreign_keys = ON;",
    )?;
    Ok(())
}

fn set_reader_pragmas(conn: &Connection) -> Result<()> {
    conn.execute_batch(&format!(
        "PRAGMA busy_timeout = {BUSY_TIMEOUT_MS}; PRAGMA foreign_keys = ON;"
    ))?;
    Ok(())
}

fn tighten_db_files(dir: &Path) {
    for name in ["state.db", "state.db-wal", "state.db-shm"] {
        let _ = tighten_file_0600(&dir.join(name));
    }
}

fn rename_corrupt_aside(dir: &Path) -> Result<PathBuf> {
    let ts = now_ms();
    let mut main_backup = dir.join(format!("state.db.corrupt-{ts}"));
    if main_backup.exists() {
        main_backup = dir.join(format!("state.db.corrupt-{ts}-{}", std::process::id()));
    }
    let suffix = main_backup
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    for name in ["state.db", "state.db-wal", "state.db-shm"] {
        let src = dir.join(name);
        if src.exists() {
            let dst_name = if name == "state.db" {
                suffix.clone()
            } else {
                format!("{name}.corrupt-{ts}")
            };
            std::fs::rename(&src, dir.join(dst_name))?;
        }
    }
    Ok(main_backup)
}

fn is_constraint_violation(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(ffi, _)
            if ffi.code == rusqlite::ffi::ErrorCode::ConstraintViolation
    )
}

/// Supervisor liveness without libc: /proc presence on Linux.
/// Unknown platforms report alive (never abandon on a guess),
/// except that a missing pid is handled by the caller.
fn pid_alive(pid: i64) -> bool {
    if pid <= 0 {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            return false;
        };
        let Some(close) = stat.rfind(')') else {
            return false;
        };
        let mut it = stat[close + 2..].split_whitespace();
        matches!(it.next(), Some("R" | "S" | "D" | "T" | "I"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        true
    }
}

fn enum_str<T: Serialize>(value: &T) -> String {
    match serde_json::to_string(value) {
        Ok(s) => s.trim_matches('"').to_owned(),
        Err(_) => String::new(),
    }
}

fn parse_enum<T: serde::de::DeserializeOwned>(s: &str) -> Result<T> {
    Ok(serde_json::from_str(&format!("{s:?}"))?)
}

fn insert_run_row(conn: &Connection, meta: &RunMeta) -> Result<()> {
    let (status, verdict, verified, exit_code) = match &meta.status {
        MetaStatus::Running => ("running", None, 0_i64, None),
        MetaStatus::Abandoned => ("abandoned", None, 0_i64, None),
        MetaStatus::Done {
            verdict,
            verified,
            exit_code,
            ..
        } => (
            "done",
            Some(enum_str(verdict)),
            i64::from(*verified),
            Some(i64::from(*exit_code)),
        ),
    };
    conn.execute(
        "INSERT INTO runs(id, scope_key, parent_run_id, kind, scope_json, framework, \
         invocation, argv_json, cwd, env_fp, tool_versions_json, tree_hash, git_head, \
         status, verdict, verified, exit_code, supervisor_pid, started_at, ended_at, \
         raw_bytes, raw_pruned, schema_version) \
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, \
         ?17, ?18, ?19, ?20, ?21, 0, ?22)",
        params![
            meta.run_id.as_str(),
            meta.scope_key,
            meta.parent_run_id.as_ref().map(|r| r.as_str().to_owned()),
            meta.kind,
            serde_json::to_string(&meta.scope)?,
            enum_str(&meta.framework),
            enum_str(&meta.invocation),
            serde_json::to_string(&meta.argv)?,
            meta.cwd,
            meta.env_fp,
            meta.tool_versions.as_ref().map(|v| v.to_string()),
            meta.tree_hash,
            meta.git_head,
            status,
            verdict,
            verified,
            exit_code,
            meta.supervisor_pid,
            meta.started_at,
            meta.ended_at,
            meta.raw_bytes,
            i64::from(meta.schema_version),
        ],
    )?;
    Ok(())
}

fn upsert_test(conn: &Connection, test: &TestId) -> Result<i64> {
    let suite_json = serde_json::to_string(&test.suite)?;
    let eco = enum_str(&test.ecosystem);
    {
        let mut stmt = conn.prepare_cached(
            "INSERT INTO tests(ecosystem, file, suite, name, params) VALUES(?1, ?2, ?3, ?4, ?5) \
             ON CONFLICT(ecosystem, file, suite, name, params) DO NOTHING",
        )?;
        stmt.execute(params![eco, test.file, suite_json, test.name, test.params])?;
    }
    let mut stmt = conn.prepare_cached(
        "SELECT id FROM tests WHERE ecosystem = ?1 AND file = ?2 AND suite = ?3 \
         AND name = ?4 AND params = ?5",
    )?;
    let id: i64 = stmt.query_row(
        params![eco, test.file, suite_json, test.name, test.params],
        |r| r.get(0),
    )?;
    Ok(id)
}

fn insert_group(conn: &Connection, run_id: &RunId, group: &MetaGroup) -> Result<()> {
    let rep = &group.group.representative;
    let (file, line, symbol) = match &rep.site {
        Some(site) => (
            Some(site.file.clone()),
            Some(i64::from(site.line)),
            site.symbol.clone(),
        ),
        None => (None, None, None),
    };
    conn.execute(
        "INSERT INTO groups(run_id, fp_strict, fp_stable, cluster, origin, kind, error_type, \
         message, file, line, symbol, count, evidence_json, rank, fp_inputs_json, \
         snippet_json, cluster_size) \
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17) \
         ON CONFLICT(run_id, fp_strict) DO UPDATE SET \
         fp_stable = excluded.fp_stable, cluster = excluded.cluster, origin = excluded.origin, \
         kind = excluded.kind, error_type = excluded.error_type, message = excluded.message, \
         file = excluded.file, line = excluded.line, symbol = excluded.symbol, \
         count = excluded.count, evidence_json = excluded.evidence_json, rank = excluded.rank, \
         fp_inputs_json = excluded.fp_inputs_json, snippet_json = excluded.snippet_json, \
         cluster_size = excluded.cluster_size",
        params![
            run_id.as_str(),
            group.group.fp_strict.as_str(),
            group.group.fp_stable.as_str(),
            serde_json::to_string(&group.group.cluster)?,
            enum_str(&rep.origin),
            enum_str(&rep.kind),
            rep.error_type,
            rep.message,
            file,
            line,
            symbol,
            i64::from(group.group.count),
            serde_json::to_string(&rep.evidence)?,
            group.rank,
            serde_json::to_string(&group.fp_inputs)?,
            group.snippet.as_ref().map(|v| v.to_string()),
            i64::from(group.group.cluster_size),
        ],
    )?;
    Ok(())
}

fn insert_occurrence(conn: &Connection, run_id: &RunId, occ: &MetaOccurrence) -> Result<()> {
    let test_id: Option<i64> = match &occ.test {
        Some(test) => Some(upsert_test(conn, test)?),
        None => None,
    };
    let (stream, start, end) = match &occ.raw_span {
        Some(span) => (
            Some(enum_str(&span.stream)),
            Some(i64::try_from(span.start).unwrap_or(i64::MAX)),
            Some(i64::try_from(span.end).unwrap_or(i64::MAX)),
        ),
        None => (None, None, None),
    };
    conn.execute(
        "INSERT INTO occurrences(run_id, fp_strict, seq, test_id, raw_stream, raw_start, \
         raw_end, frames_json) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) \
         ON CONFLICT(run_id, fp_strict, seq) DO UPDATE SET \
         test_id = excluded.test_id, raw_stream = excluded.raw_stream, \
         raw_start = excluded.raw_start, raw_end = excluded.raw_end, \
         frames_json = excluded.frames_json",
        params![
            run_id.as_str(),
            occ.fp_strict,
            occ.seq,
            test_id,
            stream,
            start,
            end,
            serde_json::to_string(&occ.frames)?,
        ],
    )?;
    Ok(())
}

fn insert_manifest(conn: &Connection, run_id: &RunId, entry: &ManifestEntry) -> Result<()> {
    conn.execute(
        "INSERT INTO manifests(run_id, path, mode, digest) VALUES(?1, ?2, ?3, ?4) \
         ON CONFLICT(run_id, path) DO UPDATE SET mode = excluded.mode, digest = excluded.digest",
        params![run_id.as_str(), entry.path, entry.mode, entry.digest],
    )?;
    Ok(())
}

/// Recompute `test_stats` from rebuilt results with the P6
/// history semantics (`history.rs`): row-count runs/fails,
/// counted flips over done eligible observations, EWMA duration
/// and flaky score over the scored window. Called by `reindex`
/// after clearing `test_stats`, so the folded base is zero.
fn recompute_test_stats(conn: &Connection) -> Result<()> {
    let mut stmt = conn.prepare("SELECT DISTINCT test_id FROM results ORDER BY test_id")?;
    let rows = stmt.query_map([], |r| r.get::<_, i64>(0))?;
    let mut test_ids: Vec<i64> = Vec::new();
    for row in rows {
        test_ids.push(row?);
    }
    drop(stmt);
    for test_id in &test_ids {
        let present = crate::history::present_stats(conn, *test_id)?;
        crate::history::write_test_stats(conn, *test_id, (0, 0, 0), &present)?;
    }
    Ok(())
}

fn parse_run_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RunRow> {
    let scope: Scope = serde_json::from_str(&row.get::<_, String>(4)?).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(4, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let framework: Framework = parse_enum(&row.get::<_, String>(5)?).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(
            5,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                e.to_string(),
            )),
        )
    })?;
    let invocation: InvocationKind = parse_enum(&row.get::<_, String>(6)?).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(
            6,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                e.to_string(),
            )),
        )
    })?;
    let argv: Vec<String> = serde_json::from_str(&row.get::<_, String>(7)?).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(7, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let tool_versions: Option<Value> = match row.get::<_, Option<String>>(10)? {
        Some(s) => Some(serde_json::from_str(&s).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(10, rusqlite::types::Type::Text, Box::new(e))
        })?),
        None => None,
    };
    let verdict: Option<Verdict> = match row.get::<_, Option<String>>(14)? {
        Some(s) => Some(parse_enum(&s).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(
                14,
                rusqlite::types::Type::Text,
                Box::new(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    e.to_string(),
                )),
            )
        })?),
        None => None,
    };
    Ok(RunRow {
        id: RunId::new(row.get::<_, String>(0)?),
        scope_key: row.get(1)?,
        parent_run_id: row.get::<_, Option<String>>(2)?.map(RunId::new),
        kind: row.get(3)?,
        scope,
        framework,
        invocation,
        argv,
        cwd: row.get(8)?,
        env_fp: row.get(9)?,
        tool_versions,
        tree_hash: row.get(11)?,
        git_head: row.get(12)?,
        status: row.get(13)?,
        verdict,
        verified: row.get::<_, i64>(15)? != 0,
        exit_code: row.get(16)?,
        supervisor_pid: row.get(17)?,
        started_at: row.get(18)?,
        ended_at: row.get(19)?,
        raw_bytes: row.get(20)?,
        raw_pruned: row.get::<_, i64>(21)? != 0,
        schema_version: row.get(22)?,
    })
}

fn parse_group_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<GroupRow> {
    let conv = |idx: usize, e: &StoreError| {
        rusqlite::Error::FromSqlConversionFailure(
            idx,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                e.to_string(),
            )),
        )
    };
    let cluster: ClusterKey = serde_json::from_str(&row.get::<_, String>(3)?)
        .map_err(|e| conv(3, &StoreError::Json(e)))?;
    let origin: Origin = parse_enum(&row.get::<_, String>(4)?).map_err(|e| conv(4, &e))?;
    let kind: DiagKind = parse_enum(&row.get::<_, String>(5)?).map_err(|e| conv(5, &e))?;
    let evidence: FieldEvidence = serde_json::from_str(&row.get::<_, String>(12)?)
        .map_err(|e| conv(12, &StoreError::Json(e)))?;
    let fp_inputs: Value = serde_json::from_str(&row.get::<_, String>(14)?)
        .map_err(|e| conv(14, &StoreError::Json(e)))?;
    let snippet: Option<Value> = match row.get::<_, Option<String>>(15)? {
        Some(s) => Some(serde_json::from_str(&s).map_err(|e| conv(15, &StoreError::Json(e)))?),
        None => None,
    };
    Ok(GroupRow {
        run_id: RunId::new(row.get::<_, String>(0)?),
        fp_strict: row.get(1)?,
        fp_stable: row.get(2)?,
        cluster,
        origin,
        kind,
        error_type: row.get(6)?,
        message: row.get(7)?,
        file: row.get(8)?,
        line: row.get(9)?,
        symbol: row.get(10)?,
        count: row.get(11)?,
        evidence,
        rank: row.get(13)?,
        fp_inputs,
        snippet,
        cluster_size: row.get(16)?,
    })
}

/// Content-addressed hermetic cache entry (ADR-030).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheEntry {
    pub key: String,
    pub unit: String,
    pub run_id: RunId,
    pub outcome: String,
    pub evidence: String,
    pub created_at: i64,
}

impl Store {
    /// Insert or replace a verified passing cache entry for `key`.
    pub fn insert_cache_entry(&self, entry: &CacheEntry) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| crate::error::StoreError::Io(std::io::Error::other(e.to_string())))?;
        conn.execute(
            "INSERT OR REPLACE INTO cache_entries(key, unit, run_id, outcome, evidence, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                entry.key,
                entry.unit,
                entry.run_id.as_str(),
                entry.outcome,
                entry.evidence,
                entry.created_at,
            ],
        )?;
        Ok(())
    }

    /// Look up a cached passing entry by content-addressed `key`.
    pub fn lookup_cache_entry(&self, key: &str) -> Result<Option<CacheEntry>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| crate::error::StoreError::Io(std::io::Error::other(e.to_string())))?;
        let mut stmt = conn.prepare_cached(
            "SELECT key, unit, run_id, outcome, evidence, created_at
             FROM cache_entries WHERE key = ?1",
        )?;
        let mut rows = stmt.query(params![key])?;
        if let Some(row) = rows.next()? {
            Ok(Some(CacheEntry {
                key: row.get(0)?,
                unit: row.get(1)?,
                run_id: RunId::new(row.get::<_, String>(2)?),
                outcome: row.get(3)?,
                evidence: row.get(4)?,
                created_at: row.get(5)?,
            }))
        } else {
            Ok(None)
        }
    }
}
