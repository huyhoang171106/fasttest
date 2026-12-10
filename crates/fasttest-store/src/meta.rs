//! `runs/<ulid>/meta.json`: the self-contained per-run record
//! (CONTRACTS §5, ARCHITECTURE §7). It is the reindex basis, so it
//! carries everything needed to rebuild the §6 rows without the DB
//! or the raw files: argv, env fingerprint, tree hash, status,
//! totals, tests/results, groups with fingerprint inputs,
//! occurrences, manifests and `schema_version`.
//!
//! Terminal status persists the [`DeriveInput`] fields plus the
//! derived `(verdict, verified, exit_code)` triple. `RunStatus` is
//! never deserialized (it has no `Deserialize` by design); readers
//! rebuild it through `RunStatus::derive` and cross-check the
//! triple.

use fasttest_core::{
    DeriveInput, Frame, Framework, InvocationKind, Outcome, RawSpan, RunId, Scope, TestId, Verdict,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{Result, StoreError};

/// Outcome tallies for a finished run (CONTRACTS §2 `data.totals`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Totals {
    /// Passed tests.
    pub passed: i64,
    /// Failed tests.
    pub failed: i64,
    /// Errored tests.
    pub errored: i64,
    /// Skipped tests.
    pub skipped: i64,
    /// Flaky tests (runner retries hid a failure).
    pub flaky: i64,
    /// Expected-failed tests.
    pub xfailed: i64,
    /// Unexpectedly-passed tests.
    pub xpassed: i64,
    /// Timed-out tests.
    pub timeout: i64,
    /// Not-run tests.
    pub not_run: i64,
    /// Build/lint/collection/crash/harness diagnostics (CONTRACTS
    /// `diagnostics_total`).
    pub diagnostics_total: i64,
}

/// One recorded test result (a `results` row plus its identity).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResultRecord {
    /// Canonical test identity.
    pub test: TestId,
    /// Attempt number for retries (0-based).
    pub attempt: i64,
    /// Observed outcome.
    pub outcome: Outcome,
    /// Wall duration, when the runner reported one.
    pub duration_ms: Option<i64>,
}

/// One tree-manifest entry (a `manifests` row): path, mode and
/// content digest as selection recorded them (ADR-009).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestEntry {
    /// Root-relative path.
    pub path: String,
    /// File mode (unix st_mode bits as recorded).
    pub mode: i64,
    /// Digest recorded at selection time.
    pub digest: String,
}

/// Meta lifecycle status. `Done` stores the derive input (so the
/// status can be rebuilt by `RunStatus::derive`, the sole
/// constructor) alongside its derived triple for SQL queries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum MetaStatus {
    /// Run row inserted, supervisor has not finished.
    Running,
    /// Supervisor died before finishing; no verdict exists.
    Abandoned,
    /// Terminal: rebuild with `RunStatus::derive(derive_input)`.
    Done {
        /// The exact input the status was derived from.
        derive_input: DeriveInput,
        /// Derived verdict (scope of truth: `derive`).
        verdict: Verdict,
        /// V1 outcome.
        verified: bool,
        /// ADR-008 exit code.
        exit_code: u8,
    },
}

/// A group as recorded into meta/DB: the core `Group` (whose
/// representative diagnostic carries origin/kind/message/site/
/// evidence) plus the ranking and fingerprint inputs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MetaGroup {
    /// The grouped diagnostic.
    pub group: fasttest_core::Group,
    /// Rank within the run (1-based, distillation order).
    pub rank: i64,
    /// Fingerprint inputs as stored (shown on collision, ADR-006).
    pub fp_inputs: Value,
    ///stored snippet JSON, when the run captured one.
    pub snippet: Option<Value>,
}

/// One stored occurrence (a `occurrences` row) with its test
/// identity inlined for reindex (the DB row holds the numeric id).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MetaOccurrence {
    /// `fp_strict` of the owning group.
    pub fp_strict: String,
    /// Sequence within the group.
    pub seq: i64,
    /// Test identity, when the occurrence belongs to a test.
    pub test: Option<TestId>,
    /// Raw byte span, when known.
    pub raw_span: Option<RawSpan>,
    /// Stack frames.
    pub frames: Vec<Frame>,
}

/// Input form of [`MetaOccurrence`] for `record_occurrences`.
#[derive(Debug, Clone, PartialEq)]
pub struct OccurrenceRecord {
    /// `fp_strict` of the owning group.
    pub fp_strict: String,
    /// Sequence within the group.
    pub seq: i64,
    /// Test identity, when the occurrence belongs to a test.
    pub test: Option<TestId>,
    /// Raw byte span, when known.
    pub raw_span: Option<RawSpan>,
    /// Stack frames.
    pub frames: Vec<Frame>,
}

/// Input form of [`MetaGroup`] for `record_groups`.
#[derive(Debug, Clone, PartialEq)]
pub struct RecordGroup {
    /// The grouped diagnostic.
    pub group: fasttest_core::Group,
    /// Rank within the run (1-based).
    pub rank: i64,
    /// Fingerprint inputs to store verbatim.
    pub fp_inputs: Value,
    /// Snippet JSON, when captured.
    pub snippet: Option<Value>,
}

/// How the supervisor's output cap ended a run (VAL-EXEC-008,
/// ADR-004 item 10). Stored so a reader in a later session renders
/// the same limit detail the producing run reported: the cap is
/// applied either while the child was alive or, for a burst that
/// finished inside one 250 ms poll window, by the post-exit
/// combined-size check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawLimit {
    /// `max_raw_bytes` (combined stdout+stderr past the cap) or
    /// `low_disk` (the `statvfs` free-space floor fired).
    pub reason: String,
    /// The configured combined cap at run time.
    pub cap_bytes: u64,
    /// Bytes past the cap when the run ended.
    pub overshoot_bytes: u64,
    /// The raw files were cut back to the cap, so the persisted
    /// artifact is bounded rather than holding the whole burst.
    pub truncated: bool,
    /// The cap was applied by the post-exit combined-size check
    /// because the child had already exited (a fast writer that
    /// outran the 250 ms size poll, so no escalation could reach it).
    pub after_exit: bool,
}

/// The self-contained per-run record stored at
/// `runs/<ulid>/meta.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunMeta {
    /// Contract schema version (1).
    pub schema_version: u32,
    /// Run ULID.
    pub run_id: RunId,
    /// Selection scope key (sha256 per ADR-009).
    pub scope_key: String,
    /// Parent run for reruns, when any.
    pub parent_run_id: Option<RunId>,
    /// Command kind: `run`, `verify`, `rerun`, `wrap`.
    pub kind: String,
    /// Selection scope (full/affected/rerun/filtered/wrap).
    pub scope: Scope,
    /// Runner framework.
    pub framework: Framework,
    /// Invocation kind (test/build/lint).
    pub invocation: InvocationKind,
    /// Exact argv that was (or will be) spawned.
    pub argv: Vec<String>,
    /// Working directory the runner was spawned in.
    pub cwd: String,
    /// Environment fingerprint.
    pub env_fp: String,
    /// Tool versions JSON, when captured.
    pub tool_versions: Option<Value>,
    /// Content-addressed tree hash, when computed.
    pub tree_hash: Option<String>,
    /// Git HEAD at run time, when known (never a selection input).
    pub git_head: Option<String>,
    /// Supervisor pid recorded at `begin_run`, when known.
    pub supervisor_pid: Option<i64>,
    /// Runs this invocation's writer open marked `abandoned` before
    /// spawning (VAL-STORE-003). Persisted so a later reconstruction
    /// (MCP terminal envelopes, `get_run_status`) re-renders the same
    /// `store_recovered` warning; additive, `schema_version` stays 1,
    /// and it is omitted entirely when nothing was recovered.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recovered_runs: Vec<String>,
    /// Start time, epoch milliseconds.
    pub started_at: i64,
    /// End/recovery time, epoch milliseconds.
    pub ended_at: Option<i64>,
    /// Combined raw byte count, when finalized.
    pub raw_bytes: Option<i64>,
    /// Output-cap detail, when the supervisor's cap ended the run
    /// (VAL-EXEC-008; additive, `schema_version` stays 1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_limit: Option<RawLimit>,
    /// Lifecycle status (see [`MetaStatus`]).
    pub status: MetaStatus,
    /// Outcome tallies, when finalized.
    pub totals: Option<Totals>,
    /// Recorded test results.
    pub tests: Vec<ResultRecord>,
    /// Recorded groups with fingerprint inputs.
    pub groups: Vec<MetaGroup>,
    /// Recorded occurrences.
    pub occurrences: Vec<MetaOccurrence>,
    /// Recorded tree-manifest entries.
    pub manifests: Vec<ManifestEntry>,
}

impl RunMeta {
    /// Parse a meta.json document held in memory.
    pub fn from_json(bytes: &[u8]) -> Result<Self> {
        Ok(serde_json::from_slice(bytes)?)
    }

    /// Serialize to the on-disk JSON form.
    pub fn to_json(&self) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec_pretty(self)?)
    }

    /// Cross-check a `Done` meta: re-deriving from the stored input
    /// must reproduce the stored triple exactly. Anything else is
    /// tampered/corrupt state, reported as an invariant violation
    /// rather than trusted.
    pub fn check_done_triple(&self) -> Result<()> {
        if let MetaStatus::Done {
            derive_input,
            verdict,
            verified,
            exit_code,
        } = &self.status
        {
            let derived = fasttest_core::RunStatus::derive(derive_input.clone());
            if derived.verdict() != *verdict
                || derived.verified() != *verified
                || derived.exit_code() != *exit_code
            {
                return Err(StoreError::Invariant {
                    message: format!(
                        "meta for {} carries triple ({verdict:?}, {verified}, {exit_code}) \
                         but derive produces ({:?}, {}, {})",
                        self.run_id,
                        derived.verdict(),
                        derived.verified(),
                        derived.exit_code()
                    ),
                });
            }
        }
        Ok(())
    }
}
