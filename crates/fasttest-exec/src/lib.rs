//! Process supervisor (ARCHITECTURE §3, ADR-003/004).
//!
//! Owns everything OS-facing that is not storage: spawning children in
//! their own process group with `/dev/null` stdin and 0600 file-backed
//! streams, the pidfd+poll wait (signal self-pipe and cancel pipe in
//! the same poll; 50 ms `try_wait` fallback), SIGINT->SIGTERM->SIGKILL
//! escalation rechecked before every signal, the combined output-size
//! cap plus `statvfs` disk guard (no file-size rlimit, R4-C4), a drop guard
//! that escalates on unwind, and the subreaper orphan sweep that kills
//! only after abnormal ends (count-only after clean exits).
//!
//! All OS calls go through safe `rustix` wrappers and `signal-hook`
//! self-pipe registration; `unsafe_code = "forbid"` holds crate-wide
//! and the unsafe spawn hook is never called (ADR-003). The `probe` tests run
//! every wrapper actually used against real children on the pinned
//! rustix version.

pub mod cancel;
pub mod cgroup;
pub mod orphan;
pub mod outcome;
pub mod signals;
pub mod spec;
pub mod supervisor;

#[cfg(test)]
mod probe;

pub use cancel::CancelToken;
pub use cgroup::cgroup_available;
pub use outcome::{
    ExecError, ExecOutcome, ExitKind, FoundArtifact, LimitReason, OrphanStatus, Progress, RawFile,
};
pub use signals::arm_early_cancel;
pub use spec::{ArtifactGlob, ArtifactSpec, CommandSpec, EnvDelta, Grace, Isolation, SweepPolicy};
pub use supervisor::{execute, prepare_detached_supervisor, prepare_supervisor_session};

use std::time::Duration;

/// `--timeout` default (CONTRACTS §1).
pub const DEFAULT_WALL_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// Escalation grace per stage (ADR-004 item 5).
pub const DEFAULT_GRACE: Duration = Duration::from_secs(2);
/// Combined stdout+stderr cap (CONTRACTS §4).
pub const DEFAULT_MAX_RAW_BYTES: u64 = 64 * 1024 * 1024;
/// `statvfs` free-space floor (ADR-004 item 10).
pub const DEFAULT_MIN_FREE_BYTES: u64 = 1024 * 1024 * 1024;
/// Combined-size check + progress cadence (ADR-004 items 8/10).
pub const SIZE_POLL_INTERVAL: Duration = Duration::from_millis(250);
/// `try_wait` fallback cadence (ADR-004 item 4).
pub const FALLBACK_POLL_INTERVAL: Duration = Duration::from_millis(50);
