//! Command specification for the supervisor (ARCHITECTURE §3, ADR-004).

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use crate::{DEFAULT_GRACE, DEFAULT_MAX_RAW_BYTES, DEFAULT_MIN_FREE_BYTES, DEFAULT_WALL_TIMEOUT};

/// Environment changes applied on top of the inherited environment
/// (unless `clear` is set, in which case only `set` entries survive).
#[derive(Clone, Debug, Default)]
pub struct EnvDelta {
    pub clear: bool,
    pub set: Vec<(OsString, OsString)>,
    pub remove: Vec<OsString>,
}

/// Escalation grace periods: wait `after_interrupt` after SIGINT before
/// SIGTERM, then `after_term` before SIGKILL (ADR-004 item 5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grace {
    pub after_interrupt: Duration,
    pub after_term: Duration,
}

impl Grace {
    pub const fn new(stage: Duration) -> Self {
        Self {
            after_interrupt: stage,
            after_term: stage,
        }
    }
}

impl Default for Grace {
    fn default() -> Self {
        Self::new(DEFAULT_GRACE)
    }
}

/// Strong isolation (ADR-004 item 7, ADR-025): run under a systemd
/// user scope and kill via `cgroup.kill`. Linux + systemd-user
/// only; `execute` errors honestly (`IsolationUnavailable`) where
/// unavailable instead of running unisolated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Isolation {
    #[default]
    None,
    Cgroup,
}

/// Orphan handling (ADR-004 item 6): sweep (kill) leftovers after
/// abnormal ends always; `Always` also sweeps after a clean exit
/// (the `--sweep-orphans` flag). After a clean exit under `OnAbnormal`
/// leftovers are only counted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SweepPolicy {
    #[default]
    OnAbnormal,
    Always,
}

/// An artifact the child may write, relative to `cwd`. Collected into
/// `runs/<id>/artifacts/<name>` after the child exits. Artifacts are
/// never subject to the raw-output cap (VAL-EXEC-008).
#[derive(Clone, Debug)]
pub struct ArtifactSpec {
    pub source: PathBuf,
    pub name: String,
}

/// A glob of artifacts the child may write under `cwd`
/// (`**/target/surefire-reports/TEST-*.xml` for Maven,
/// `**/build/test-results/**/TEST-*.xml` for Gradle,
/// `**/TestResults/*.trx` for dotnet). `*` matches within a
/// path segment, `**` across segments. Matched files are
/// collected with the same pre-spawn freshness snapshot as
/// fixed artifacts, so a stale report left by an earlier run
/// is never read as current (T10, VAL-ADAPT2-002).
#[derive(Clone, Debug)]
pub struct ArtifactGlob {
    pub pattern: String,
}

/// Everything the supervisor needs to run one command. `new` fills the
/// CONTRACTS/ADR-004 defaults; callers override fields per run.
#[derive(Clone, Debug)]
pub struct CommandSpec {
    pub argv: Vec<OsString>,
    pub cwd: PathBuf,
    pub env: EnvDelta,
    pub artifacts: Vec<ArtifactSpec>,
    /// Glob-discovered artifacts (mtime-discovered Tier-2
    /// runners: Maven, Gradle, dotnet TRX).
    pub artifact_globs: Vec<ArtifactGlob>,
    /// Wall-clock deadline before SIGINT escalation (`--timeout`).
    pub wall: Duration,
    pub grace: Grace,
    /// Combined stdout+stderr cap (`--max-raw-bytes`, default 64 MiB).
    pub max_raw_bytes: u64,
    /// `statvfs` free-space floor on the state volume; below this the
    /// supervisor escalates with `OutputLimit`/`LowDisk` (ADR-004.10).
    pub min_free_bytes: u64,
    pub isolate: Isolation,
    /// `MemoryMax` property for the scope (`--isolate=cgroup` only),
    /// systemd size syntax ("8G"). Empty means no memory limit.
    pub cgroup_memory_max: String,
    /// `CPUQuota` property for the scope ("400%" = 4 cores). Empty
    /// means no CPU quota.
    pub cgroup_cpu_quota: String,
    pub sweep: SweepPolicy,
    /// Both streams to the one stdout file (cargo test ordering,
    /// ADR-021). The stderr file is still created, empty.
    pub merge_streams: bool,
    /// Force the `try_wait` polling wait even when pidfd is available
    /// (old kernels / macOS simulation; also the VAL-EXEC-010 test hook).
    pub force_fallback_wait: bool,
}

impl CommandSpec {
    pub fn new(argv: Vec<OsString>, cwd: PathBuf) -> Self {
        Self {
            argv,
            cwd,
            env: EnvDelta::default(),
            artifacts: Vec::new(),
            artifact_globs: Vec::new(),
            wall: DEFAULT_WALL_TIMEOUT,
            grace: Grace::default(),
            max_raw_bytes: DEFAULT_MAX_RAW_BYTES,
            min_free_bytes: DEFAULT_MIN_FREE_BYTES,
            isolate: Isolation::None,
            cgroup_memory_max: "8G".to_owned(),
            cgroup_cpu_quota: "400%".to_owned(),
            sweep: SweepPolicy::OnAbnormal,
            merge_streams: false,
            force_fallback_wait: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn defaults_match_contract() {
        let s = CommandSpec::new(vec![OsString::from("x")], PathBuf::from("/tmp"));
        assert_eq!(s.wall, Duration::from_secs(30 * 60));
        assert_eq!(s.grace.after_interrupt, Duration::from_secs(2));
        assert_eq!(s.grace.after_term, Duration::from_secs(2));
        assert_eq!(s.max_raw_bytes, 64 * 1024 * 1024);
        assert_eq!(s.min_free_bytes, 1024 * 1024 * 1024);
        assert_eq!(s.sweep, SweepPolicy::OnAbnormal);
        assert_eq!(s.isolate, Isolation::None);
        assert_eq!(s.cgroup_memory_max, "8G");
        assert_eq!(s.cgroup_cpu_quota, "400%");
        assert!(!s.merge_streams);
        assert!(!s.force_fallback_wait);
    }
}
