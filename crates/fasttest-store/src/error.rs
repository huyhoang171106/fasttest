//! Store errors. Usage-shaped failures (bad ref, short prefix) map to
//! CONTRACTS exit 2 and infra-shaped ones (io/sqlite/read-only) to
//! exit 3 at the service layer; this crate only classifies.

use std::path::PathBuf;

/// Result alias for store operations.
pub type Result<T> = std::result::Result<T, StoreError>;

/// Every failure `fasttest-store` can return.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// Filesystem failure (state dir, run dir, meta.json).
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// SQLite failure (including migration failures).
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// JSON (meta.json, JSON columns, DeriveInput) failure.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    /// A state-dir path component (or the dir itself) is a symlink:
    /// refused per T12, nothing is created through the link.
    #[error("refusing symlinked state path: {}", .0.display())]
    SymlinkRefused(PathBuf),
    /// State dir exists but is owned by another uid (T12).
    #[error("state path {path:?} owned by uid {uid}, expected {euid}")]
    NotOwned {
        /// The offending path.
        path: PathBuf,
        /// Owner uid read from metadata.
        uid: u32,
        /// Effective uid of this process.
        euid: u32,
    },
    /// The path cannot serve as a state dir (not a directory, no home).
    #[error("invalid state dir {path:?}: {reason}")]
    InvalidStateDir {
        /// The offending path.
        path: PathBuf,
        /// Why it is invalid.
        reason: String,
    },
    /// Neither XDG_STATE_HOME nor HOME is set to resolve a default.
    #[error("cannot resolve default state dir: neither XDG_STATE_HOME nor HOME is set")]
    HomeNotFound,
    /// The database belongs to a newer schema and was opened
    /// read-only; writes are rejected instead of downgrading.
    #[error("store is read-only (newer schema version)")]
    ReadOnly,
    /// Run reference does not match any run.
    #[error("run not found: {reference}")]
    RunNotFound {
        /// The reference as given (`last` or a prefix).
        reference: String,
    },
    /// Run prefix matches more than one run.
    #[error("ambiguous run prefix {reference}: {matches} runs match")]
    AmbiguousRunRef {
        /// The prefix as given.
        reference: String,
        /// How many runs share it.
        matches: usize,
    },
    /// Run reference is malformed (e.g. shorter than 6 chars).
    #[error("invalid run reference {reference}: {reason}")]
    InvalidRunRef {
        /// The reference as given.
        reference: String,
        /// Why it is invalid.
        reason: String,
    },
    /// Group reference does not match any group of the resolved run.
    #[error("group not found: {reference}")]
    GroupNotFound {
        /// The reference as given.
        reference: String,
    },
    /// The 12-hex fingerprint part matches several groups.
    #[error("ambiguous group reference {reference}: {matches} groups match")]
    AmbiguousGroupRef {
        /// The reference as given.
        reference: String,
        /// How many groups share the 12-hex prefix.
        matches: usize,
    },
    /// Group reference is malformed (`<run_prefix>=6>:<12hex>`).
    #[error("invalid group reference {reference}: {reason}")]
    InvalidGroupRef {
        /// The reference as given.
        reference: String,
        /// Why it is invalid.
        reason: String,
    },
    /// ULID generation collided with existing ids on every retry
    /// (the UNIQUE constraint is the backstop, ADR-010).
    #[error("could not mint a unique run id after {attempts} attempts")]
    RunIdCollision {
        /// Attempts made.
        attempts: u32,
    },
    /// A run id string is not a 26-char Crockford ULID.
    #[error("invalid run id {id:?}: not a ULID")]
    InvalidRunId {
        /// The id as given.
        id: String,
    },
    /// Stored state violates an invariant (e.g. a verdict/verified/
    /// exit triple `RunStatus::derive` can never produce).
    #[error("store invariant violated: {message}")]
    Invariant {
        /// Description of the violation.
        message: String,
    },
}
