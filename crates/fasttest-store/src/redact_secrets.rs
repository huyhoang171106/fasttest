//! Per-run redaction secrets recorded at write time (T3, ADR-012).
//!
//! Env-secret redaction must be self-contained: a reader in a *new*
//! shell cannot know the producing run's environment. The service
//! collects the secret values once, while it still has the producing
//! environment, and records them here next to `meta.json` (0600)
//! so every later read can re-apply redaction even though raw stream
//! files stay verbatim on disk (VAL-EXEC-009). Stored derived strings
//! are themselves redacted before persistence, so this file only
//! backs surfaces that read raw bytes (`raw`, snippets).

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::Result;
use fasttest_core::RunId;

/// Redaction inputs collected from the producing process.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunSecrets {
    /// Values of env names matching the secret-name rule, ≥ 8 chars.
    #[serde(default)]
    pub secrets: Vec<String>,
    /// `[redact] extra_patterns` in force for the producing run. A
    /// later session does not necessarily carry the same config, so
    /// raw windows (`raw`, freshly-read snippet lines) could not be
    /// redacted from its own environment alone. Additive: an older
    /// `secrets.json` deserializes with an empty list.
    #[serde(default)]
    pub patterns: Vec<String>,
}

/// File name inside `runs/<ulid>/`.
pub const RUN_SECRETS_FILE: &str = "secrets.json";

fn path_for(dir: &Path, id: &RunId) -> std::path::PathBuf {
    dir.join("runs").join(id.as_str()).join(RUN_SECRETS_FILE)
}

/// Record the producing run's redaction inputs (0600, atomic). An
/// empty set writes nothing: `read_run_secrets` then answers `None`
/// and readers fall back to their own environment/config.
pub fn write_run_secrets(dir: &Path, id: &RunId, secrets: &RunSecrets) -> Result<()> {
    if secrets.secrets.is_empty() && secrets.patterns.is_empty() {
        return Ok(());
    }
    let bytes = serde_json::to_vec(secrets)?;
    crate::layout::write_file_0600_atomic(&path_for(dir, id), &bytes)
}

/// The recorded redaction inputs for a run, when the producing
/// process had any. A missing/unreadable file is simply `None`:
/// redaction then uses the reader's environment (never a hard
/// failure).
pub fn read_run_secrets(dir: &Path, id: &RunId) -> Option<RunSecrets> {
    let bytes = std::fs::read(path_for(dir, id)).ok()?;
    serde_json::from_slice(&bytes).ok()
}
