//! Result types of a supervised run (ARCHITECTURE §3).

use std::fmt;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

/// How the child ended. Escalation reasons (`TimedOut`, `Cancelled`,
/// `OutputLimit`) take precedence over the raw wait status: a child
/// that exits 0 from its SIGINT handler after the deadline still timers
/// out (VAL-EXEC-004). `Signal(_)` means the child died by a signal the
/// supervisor did not send (crash/OOM surface for core, ADR-008).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitKind {
    Code(i32),
    Signal(i32),
    TimedOut,
    Cancelled,
    OutputLimit,
    /// Spawn failed; `execute` reports this as `ExecError::SpawnFailed`
    /// today, the variant is kept for ARCHITECTURE §3 parity.
    SpawnFailed,
}

/// Why an `OutputLimit` escalation fired.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LimitReason {
    /// Combined raw bytes passed `max_raw_bytes` (T6).
    MaxRawBytes,
    /// `statvfs` free space fell below the floor (ADR-004 item 10).
    LowDisk,
}

impl LimitReason {
    /// Machine-readable name used on the CLI/MCP envelope
    /// (`data.raw.limit.reason`) and in `meta.json`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MaxRawBytes => "max_raw_bytes",
            Self::LowDisk => "low_disk",
        }
    }
}

/// Orphan outcome (ADR-004 item 6).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OrphanStatus {
    /// Leftovers were killed (abnormal end, or `SweepPolicy::Always`).
    Swept,
    /// Clean end: leftovers counted in `orphans_remaining`, left alive.
    #[default]
    Counted,
    /// No safe sweep possible (no pidfd / no /proc): nothing was killed
    /// and counts are best-effort. Never signal numeric pids blind.
    Unknown,
}

#[derive(Clone, Debug)]
pub struct RawFile {
    pub path: PathBuf,
    pub bytes: u64,
}

#[derive(Clone, Debug)]
pub struct FoundArtifact {
    pub name: String,
    pub source: PathBuf,
    pub stored: Option<PathBuf>,
    pub bytes: u64,
    pub present: bool,
}

#[derive(Clone, Debug)]
pub struct ExecOutcome {
    pub exit: ExitKind,
    pub duration: Duration,
    pub stdout: RawFile,
    pub stderr: RawFile,
    pub artifacts: Vec<FoundArtifact>,
    pub orphans_killed: u32,
    pub orphans_remaining: u32,
    pub orphans: OrphanStatus,
    /// Bytes past the cap the run actually produced, measured
    /// against the dead child's raw files before any truncation:
    /// the whole burst for a fast writer, at most one 250 ms poll
    /// interval of output otherwise (VAL-EXEC-008, ADR-004 item 10).
    pub overshoot_bytes: u64,
    pub limit_reason: Option<LimitReason>,
    /// The output cap was applied by the final combined-size check
    /// after the child had already exited, so no escalation signal
    /// could reach it (a fast writer cannot post-date the poll).
    /// `false` when the limit fired while the child was alive.
    pub output_limit_after_exit: bool,
    /// The raw files were cut back to the cap after the child exited,
    /// so the persisted artifact is bounded at the cap instead of
    /// holding the whole burst (preserving head+tail and a stderr
    /// floor). `false` whenever nothing was over the cap (every
    /// under-cap run, including a `LowDisk` limit under `max_raw_bytes`).
    pub raw_truncated: bool,
    pub child_pid: u32,
    /// The systemd scope cgroup the child ran in (`--isolate=cgroup`
    /// runs where the path was captured before the child exited).
    /// `None` for unisolated runs.
    pub cgroup_path: Option<PathBuf>,
    /// Isolation was requested but the scope cgroup path was
    /// never captured (the leader exited before registration
    /// became observable, or registration never happened), so
    /// `cgroup.kill` handling was unavailable for this run.
    /// Surfaced as the `cgroup_capture_failed` warning by the
    /// service layer — never silent (M4 scrutiny). `false` for
    /// unisolated runs and for captured isolated runs.
    pub cgroup_capture_failed: bool,
}

/// Approximate mid-run progress (ADR-004 item 8). Counts only ever
/// describe the raw files so far; the authoritative parse runs once,
/// after exit. `approximate` is therefore always `true`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub stdout_bytes: u64,
    pub stderr_bytes: u64,
    pub elapsed: Duration,
    pub approximate: bool,
}

#[derive(Debug)]
pub enum ExecError {
    SpawnFailed(io::Error),
    Io(io::Error),
    /// `--isolate=cgroup` requested but unavailable here (no Linux,
    /// no systemd-run, no user bus, no cgroup v2). The run is NOT
    /// started unisolated; callers surface this as an infra error.
    IsolationUnavailable(String),
    /// Empty argv.
    InvalidSpec(&'static str),
    /// The parent changed while arming the parent-death signal
    /// (detached-supervisor setup race, ADR-004 item 1).
    ParentChanged,
}

impl fmt::Display for ExecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SpawnFailed(e) => write!(f, "spawn failed: {e}"),
            Self::Io(e) => write!(f, "io error: {e}"),
            Self::IsolationUnavailable(why) => {
                write!(f, "cgroup isolation unavailable: {why}")
            }
            Self::InvalidSpec(what) => write!(f, "invalid command spec: {what}"),
            Self::ParentChanged => write!(f, "parent changed during supervisor setup"),
        }
    }
}

impl std::error::Error for ExecError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::SpawnFailed(e) | Self::Io(e) => Some(e),
            Self::IsolationUnavailable(_) | Self::InvalidSpec(_) | Self::ParentChanged => None,
        }
    }
}

impl From<io::Error> for ExecError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}
