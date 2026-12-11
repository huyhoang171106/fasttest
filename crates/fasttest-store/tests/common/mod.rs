//! Shared helpers for store integration tests. `must` replaces
//! `unwrap`/`expect` (workspace clippy denies both under `-D warnings`).

#![allow(dead_code)]

use std::fmt::Debug;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use fasttest_core::{
    ClusterKey, DeriveInput, Diagnostic, Evidence, ExitAgreement, FieldEvidence, Fp, Frame,
    FrameOrigin, Framework, Group, InvocationKind, Origin, RawSpan, RawStream, Scope, ScopeKind,
    Site, TestId,
};
use fasttest_store::NewRun;

pub fn must<T, E: Debug>(r: Result<T, E>, what: &str) -> T {
    match r {
        Ok(v) => v,
        Err(e) => panic!("{what}: {e:?}"),
    }
}

/// Bounded busy-retry for `Store::open_writer` under parallel
/// test load (P6 hardening from the p1 concurrency flake: a
/// `DatabaseBusy` at helper open with no retry). Retries only
/// locked/busy-shaped errors, up to ~2 s total, then fails hard.
pub fn open_writer_retry(dir: &Path) -> fasttest_store::Store {
    let mut delay_ms: u64 = 10;
    let mut waited_ms: u64 = 0;
    loop {
        match fasttest_store::Store::open_writer(dir) {
            Ok(store) => return store,
            Err(e) => {
                let text = e.to_string().to_ascii_lowercase();
                let busy = text.contains("locked") || text.contains("busy");
                if !busy || waited_ms >= 2000 {
                    panic!("open_writer_retry {dir:?}: {e:?}");
                }
                std::thread::sleep(std::time::Duration::from_millis(delay_ms));
                waited_ms += delay_ms;
                delay_ms = (delay_ms * 2).min(200);
            }
        }
    }
}

static COUNTER: AtomicUsize = AtomicUsize::new(0);

pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub fn new(tag: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path =
            std::env::temp_dir().join(format!("fasttest-store-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        must(std::fs::create_dir_all(&path), "create tempdir");
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn join(&self, rel: &str) -> PathBuf {
        self.path.join(rel)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// A `NewRun` for a plain full-scope cargo test run whose supervisor
/// is this (alive) test process.
pub fn new_run() -> NewRun {
    NewRun {
        scope_key: "scope-key-1".to_owned(),
        parent_run_id: None,
        kind: "run".to_owned(),
        scope: Scope::full_plain(),
        framework: Framework::Cargo,
        invocation: InvocationKind::Test,
        argv: vec!["cargo".to_owned(), "test".to_owned()],
        cwd: PathBuf::from("/repo"),
        env_fp: "envfp1".to_owned(),
        tool_versions: None,
        tree_hash: Some("treehash1".to_owned()),
        git_head: Some("deadbeef".to_owned()),
        supervisor_pid: Some(i64::from(std::process::id())),
        recovered_runs: Vec::new(),
        started_at: None,
    }
}

/// A passing `DeriveInput` that satisfies every V1 conjunct for the
/// given scope kind (scope still gates `verified`).
pub fn passing_derive(scope_kind: ScopeKind) -> DeriveInput {
    DeriveInput {
        scope_kind,
        candidate_verdict: fasttest_core::Verdict::Passed,
        min_evidence: Evidence::Parsed,
        exit_agreement: ExitAgreement::Agrees,
        invocation: InvocationKind::Test,
        tests_run: 5,
        error_diagnostics: 0,
        doctests_complete: true,
        plugin_loaded: false,
        allow_unverified: false,
        flaky_pass: false,
        allow_empty: false,
        scoped_pass: false,
    }
}

pub fn sample_test_id() -> TestId {
    TestId {
        ecosystem: fasttest_core::Ecosystem::Rust,
        file: "src/lib.rs".to_owned(),
        suite: vec!["tests".to_owned()],
        name: "test_x".to_owned(),
        params: String::new(),
    }
}

pub fn sample_group() -> Group {
    Group {
        fp_strict: Fp::new("a".repeat(64)),
        fp_stable: Fp::new("b".repeat(64)),
        cluster: ClusterKey {
            origin: Origin::Test,
            kind: fasttest_core::DiagKind::TestFailure,
            file: "src/lib.rs".to_owned(),
            line: 10,
            discriminant: "boom".to_owned(),
        },
        cluster_size: 1,
        representative: Diagnostic {
            origin: Origin::Test,
            kind: fasttest_core::DiagKind::TestFailure,
            test: Some(sample_test_id()),
            error_type: Some("AssertionError".to_owned()),
            message: "boom 401".to_owned(),
            site: Some(Site {
                file: "src/lib.rs".to_owned(),
                line: 10,
                col: Some(5),
                symbol: Some("test_x".to_owned()),
            }),
            frames: vec![Frame {
                file: "src/lib.rs".to_owned(),
                line: 10,
                col: Some(5),
                func: Some("test_x".to_owned()),
                origin: FrameOrigin::User,
            }],
            raw_span: Some(RawSpan {
                stream: RawStream::Stdout,
                start: 0,
                end: 10,
            }),
            evidence: FieldEvidence {
                outcome: Evidence::Structured,
                message: Evidence::Structured,
                frames: Evidence::Structured,
                location: Evidence::Structured,
            },
        },
        count: 1,
    }
}

pub fn dead_pid() -> i64 {
    // Spawn and reap a trivial child; its pid is dead afterwards
    // (barring immediate reuse, which the /proc check still reports
    // as alive, so callers must not see abandonment skipped often).
    let mut child = must(std::process::Command::new("true").spawn(), "spawn true");
    let pid = i64::from(child.id());
    must(child.wait(), "wait true");
    pid
}

#[cfg(unix)]
pub fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    must(std::fs::metadata(path), "metadata")
        .permissions()
        .mode()
        & 0o777
}
