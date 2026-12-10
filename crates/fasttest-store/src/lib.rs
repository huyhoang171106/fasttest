//! SQLite WAL store (ARCHITECTURE §7, ADR-010/011, CONTRACTS §6).
//!
//! Owns the schema and migrations (forward-only, one transaction
//! per version, newer DBs open read-only), the state-dir layout
//! (0700/0600, symlinks refused, T12), the `running`-row-before-
//! spawn lifecycle with `abandoned` recovery, ULID run ids with
//! prefix/group references, and corruption recovery + `reindex`
//! from the self-contained `runs/<ulid>/meta.json` records.
//!
//! `RunStatus` is rebuilt from persisted columns/`DeriveInput`
//! through `RunStatus::derive` only; it is never deserialized.

pub mod error;
pub mod history;
pub mod ids;
pub mod layout;
pub mod meta;
pub mod migrate;
pub mod redact_secrets;
pub mod status;
pub mod store;

pub use error::{Result, StoreError};
pub use fasttest_core::{DeriveInput, RunPhase, RunStatus};
pub use history::{
    FLAKY_ALPHA, FLAKY_WINDOW, FlakyEntry, FlakyStats, GcReport, GroupHistoryEntry, HistoryEntry,
    Obs, RetentionConfig, TestStatsRow, counted_flip, flaky_stats, outcome_eligible,
    outcome_polarity,
};
pub use ids::{
    FP12_LEN, GROUP_REF_RUN_PREFIX, GroupRef, MIN_RUN_PREFIX, format_group_ref, is_valid_run_id,
    new_run_id, parse_group_ref, parse_run_id, validate_run_ref,
};
pub use layout::{
    PreparedStateDir, ResolvedStateDir, StateDirRequest, StateDirSource, ensure_layout,
    prepare_state_dir, resolve_state_dir, resolve_state_dir_from_env, workspace_dir_name,
};
pub use meta::{
    ManifestEntry, MetaGroup, MetaOccurrence, MetaStatus, OccurrenceRecord, RawLimit, RecordGroup,
    ResultRecord, RunMeta, Totals,
};
pub use migrate::{CURRENT_USER_VERSION, MIGRATION_0001_SQL, MIGRATIONS, is_corruption_error};
pub use redact_secrets::{RUN_SECRETS_FILE, RunSecrets, read_run_secrets, write_run_secrets};
pub use status::rebuild_status;
pub use store::{
    Completion, GroupRow, NewRun, OccurrenceRow, ReindexReport, ResultRow, RunRow, Store,
};

#[cfg(test)]
mod tests {
    #[test]
    fn scaffold_compiles() {
        assert_eq!(fasttest_core::SCHEMA_VERSION, 1);
        assert_eq!(crate::CURRENT_USER_VERSION, 2);
    }
}
