//! Domain model types (ARCHITECTURE §2, ADR-006/007/008/013).
//!
//! Pure data: no I/O, no environment access. `RunStatus` is the one
//! exception to plain-field style — its fields are private and
//! `RunStatus::derive` (see `derive` module) is its sole constructor.

use serde::{Deserialize, Serialize};

/// Run identifier: a ULID string (ADR-010).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RunId(String);

impl RunId {
    /// Wrap an already-generated ULID string. Generation (and its
    /// collision retry) lives in the bin/store layer; core only carries it.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The ULID string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for RunId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<String> for RunId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for RunId {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

/// A machine-readable selection reason (S3: every Full carries ≥1).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Reason(pub String);

impl std::fmt::Display for Reason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<String> for Reason {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for Reason {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

/// The scope discriminator carried by `DeriveInput` (canonical §2 table).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeKind {
    Full,
    Affected,
    Rerun,
    Filtered,
    Wrap,
}

/// Full scope value with payloads (service/store layer). `RunStatus`
/// stores only the `ScopeKind`; reasons/parentage travel alongside it
/// in the service envelope and the store row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Scope {
    /// Full scope. `reasons` is empty for plain full runs
    /// (serialized away, keeping the `{"kind":"full"}` shape);
    /// classifier-driven Full selections carry their S3 reasons.
    Full {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        reasons: Vec<Reason>,
    },
    /// Affected (subset) scope from ADR-009 selection: mapping
    /// reasons plus the selector tier (`graph`/`native`) and the
    /// selected packages/files when known.
    Affected {
        reasons: Vec<Reason>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tier: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        selected: Vec<String>,
    },
    Rerun {
        of: RunId,
    },
    Filtered,
    Wrap,
}

impl Scope {
    /// Plain full scope (no classifier reasons).
    pub fn full_plain() -> Self {
        Self::Full {
            reasons: Vec::new(),
        }
    }

    /// Classifier Full scope with machine-readable reasons (S3).
    pub fn full_with_reasons(reasons: Vec<String>) -> Self {
        Self::Full {
            reasons: reasons.into_iter().map(Reason::from).collect(),
        }
    }

    /// Affected subset scope from selection.
    pub fn affected(tier: &str, reasons: Vec<String>, selected: Vec<String>) -> Self {
        Self::Affected {
            reasons: reasons.into_iter().map(Reason::from).collect(),
            tier: Some(tier.to_owned()),
            selected,
        }
    }
}

impl Scope {
    /// The discriminator.
    pub fn kind(&self) -> ScopeKind {
        match self {
            Self::Full { .. } => ScopeKind::Full,
            Self::Affected { .. } => ScopeKind::Affected,
            Self::Rerun { .. } => ScopeKind::Rerun,
            Self::Filtered => ScopeKind::Filtered,
            Self::Wrap => ScopeKind::Wrap,
        }
    }
}

/// What kind of invocation ran (ADR-013); defines the V1 success rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InvocationKind {
    Test,
    Build,
    Lint,
}

/// Runner framework. The shared JUnit parser is not a selectable runner
/// (CONTRACTS §3); it exists here as a parse provenance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Framework {
    Cargo,
    Nextest,
    Igl,
    Pytest,
    Vitest,
    Jest,
    GoTest,
    Tsc,
    Eslint,
    Ruff,
    Clippy,
    Maven,
    Gradle,
    Dotnet,
    Playwright,
    Junit,
    Generic,
}

/// Ecosystem a test id belongs to. Keyed by ecosystem, not framework,
/// so switching cargo → nextest → igl keeps history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ecosystem {
    Rust,
    Python,
    Js,
    Go,
    Ts,
    Jvm,
    Dotnet,
    Other,
}

/// Canonical test identity. `file` is "" when unknown (never NULL:
/// SQLite treats NULLs as distinct in UNIQUE), `params` is "" when the
/// test takes no parameters.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TestId {
    pub ecosystem: Ecosystem,
    pub file: String,
    pub suite: Vec<String>,
    pub name: String,
    pub params: String,
}

/// Per-test outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Passed,
    Failed,
    Errored,
    Skipped,
    XFailed,
    XPassed,
    Timeout,
    NotRun,
}

/// Diagnostic origin (ADR-013). Ranking order is defined by the
/// distillation pipeline, not by declaration order here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Build,
    Lint,
    Test,
    Collection,
    Crash,
    Harness,
}

/// Evidence strength for one field of a diagnostic.
/// Ord: Heuristic < Parsed < Structured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Evidence {
    Heuristic,
    Parsed,
    Structured,
}

/// Per-field evidence (ADR-007). The run-level value is the minimum
/// over these outcome-bearing fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FieldEvidence {
    pub outcome: Evidence,
    pub message: Evidence,
    pub frames: Evidence,
    pub location: Evidence,
}

impl FieldEvidence {
    /// Minimum over all fields; this is the run-level evidence input
    /// to `RunStatus::derive`.
    pub fn minimum(&self) -> Evidence {
        self.outcome
            .min(self.message)
            .min(self.frames)
            .min(self.location)
    }
}

/// Diagnostic kind within an origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagKind {
    CompileError,
    TypeError,
    CollectionError,
    TestFailure,
    TestError,
    SuiteError,
    LintError,
    Crash,
    Timeout,
    ParseError,
}

/// Coarse frame classification (ARCHITECTURE §4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameOrigin {
    Dependency,
    Runtime,
    User,
    Unknown,
}

/// One stack frame. Parsers cap frames at 64 per diagnostic.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Frame {
    pub file: String,
    pub line: u32,
    pub col: Option<u32>,
    pub func: Option<String>,
    pub origin: FrameOrigin,
}

/// A source site (fingerprint input).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Site {
    pub file: String,
    pub line: u32,
    pub col: Option<u32>,
    pub symbol: Option<String>,
}

/// Which raw stream a span points into.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RawStream {
    Stdout,
    Stderr,
}

/// Byte range into a persisted raw log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RawSpan {
    pub stream: RawStream,
    pub start: u64,
    pub end: u64,
}

/// One parsed diagnostic. `message` is capped at 8 KiB by parsers
/// (overflow counted, never silently kept whole).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    pub origin: Origin,
    pub kind: DiagKind,
    pub test: Option<TestId>,
    pub error_type: Option<String>,
    pub message: String,
    pub site: Option<Site>,
    pub frames: Vec<Frame>,
    pub raw_span: Option<RawSpan>,
    pub evidence: FieldEvidence,
}

/// Fingerprint hex (`fp_strict` / `fp_stable`, ADR-006).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Fp(String);

impl Fp {
    /// Wrap a computed fingerprint hex string.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The hex string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for Fp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Presentation-only cluster key (ADR-006). Clusters never merge groups.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ClusterKey {
    pub origin: Origin,
    pub kind: DiagKind,
    pub file: String,
    pub line: u32,
    pub discriminant: String,
}

/// A group of diagnostics sharing one `fp_strict`. All occurrences are
/// stored; `detail` paginates them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    pub fp_strict: Fp,
    pub fp_stable: Fp,
    pub cluster: ClusterKey,
    pub cluster_size: u32,
    pub representative: Diagnostic,
    pub count: u32,
}

/// An exit/parse contradiction (ADR-008), as computed by the adapter
/// from its per-framework exit policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Contradiction {
    /// Child exited non-zero but no failures were parsed. The service
    /// synthesizes a group of this kind holding the stderr tail.
    NonZeroExitWithoutParsedFailures,
    /// Child exited 0 but failures were parsed (wrapper swallowed the code).
    ZeroExitWithParsedFailures,
    /// Child was killed by a signal fasttest did not send
    /// (possible OOM); the synthetic group kind is `crash`.
    KilledByUnsentSignal { signal: i32 },
}

impl Contradiction {
    /// Stable synthetic group kind for this contradiction (ADR-008).
    pub fn group_kind(&self) -> &'static str {
        match self {
            Self::NonZeroExitWithoutParsedFailures => "nonzero_exit_without_parsed_failures",
            Self::ZeroExitWithParsedFailures => "zero_exit_with_parsed_failures",
            Self::KilledByUnsentSignal { .. } => "crash",
        }
    }
}

/// Adapter-computed agreement between child exit and parsed results.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExitAgreement {
    Agrees,
    Contradicts(Contradiction),
    Unknown,
}

/// Terminal run verdict. Running runs have no verdict (`RunPhase`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Passed,
    PassedWithFlaky,
    Failed,
    NoTests,
    Timeout,
    Interrupted,
    OutputLimit,
    InfraError,
    Unparsed,
    Internal,
}
