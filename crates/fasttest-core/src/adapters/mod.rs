//! Runner adapters: pure parsers (ARCHITECTURE §4, ADR-005/007/008/021).
//!
//! Split per ADR-005: this module is the pure half — `Parser::parse`
//! turns raw streams + artifacts into diagnostics, per-test outcomes,
//! totals, a candidate verdict, and an exit agreement. The bin crate's
//! `adapters` module is the process-facing half (`detect`/`plan`/
//! `rerun`/allowlist). Parsers never panic and bound their inputs;
//! partial results are returned with `incomplete: true` rather than
//! dropped (VAL-ADAPT1-008).

pub mod cargo;
pub mod clippy;
pub mod common;
pub mod dotnet;
pub mod eslint;
pub mod generic;
pub mod go;
pub mod gradle;
pub mod igl;
pub mod jest;
pub mod junit;
pub mod junit_fw;
pub mod maven;
pub mod nextest;
pub mod playwright;
pub mod pytest;
pub mod ruff;
pub mod tsc;
pub mod vitest;

pub use cargo::CargoParser;
pub use clippy::ClippyParser;
pub use dotnet::DotnetParser;
pub use eslint::EslintParser;
pub use generic::GenericParser;
pub use go::GoParser;
pub use gradle::GradleParser;
pub use igl::IglParser;
pub use jest::JestParser;
pub use junit::{JunitCtx, JunitParser, parse_junit};
pub use maven::MavenParser;
pub use nextest::NextestParser;
pub use playwright::PlaywrightParser;
pub use pytest::PytestParser;
pub use ruff::RuffParser;
pub use tsc::TscParser;
pub use vitest::VitestParser;

use std::io::Read;

use serde::{Deserialize, Serialize};

use crate::model::{
    Diagnostic, Evidence, ExitAgreement, Framework, InvocationKind, Outcome, TestId, Verdict,
};

/// Hard cap on bytes read from any one raw stream by a parser. The
/// exec supervisor already caps raw output (default 64 MiB); this is
/// defense in depth for direct parser use.
pub const MAX_STREAM_BYTES: u64 = 256 * 1024 * 1024;
/// Cap on per-diagnostic message bytes (Diagnostic contract; the
/// distillation grouping re-applies the same cap).
pub const MAX_MESSAGE_BYTES: usize = 8192;
/// Cap on frames kept per diagnostic.
pub const MAX_FRAMES: usize = 64;
/// Cap on JUnit testcases materialized by the shared parser.
pub const MAX_JUNIT_TESTCASES: usize = 250_000;

/// How the child ended, as the supervisor reported it. Mirrors
/// `fasttest_exec::ExitKind` without making core depend on exec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitInfo {
    Code(i32),
    Signal(i32),
    TimedOut,
    Cancelled,
    OutputLimit,
}

impl ExitInfo {
    /// Convert a plain process exit code.
    pub fn code(c: i32) -> Self {
        Self::Code(c)
    }
}

/// One artifact input for a parser (e.g. nextest's JUnit file).
#[derive(Debug, Clone)]
pub struct ArtifactInput {
    pub name: String,
    pub bytes: Vec<u8>,
}

/// Everything a parser needs besides the two raw streams.
#[derive(Debug, Clone)]
pub struct ParseCtx {
    pub artifacts: Vec<ArtifactInput>,
    pub exit: ExitInfo,
    /// Test | Build | Lint (ADR-013).
    pub invocation: InvocationKind,
    /// Repo root (absolute) for frame classification; "" if unknown.
    pub root: String,
    /// Whether the target has doctests, when known externally
    /// (`cargo metadata`, nextest). `None` = derive from artifacts.
    pub doctest_capable: Option<bool>,
}

/// Artifact name the P5 reporter plugins write (ADR-017): JSONL
/// records appended O_APPEND-style by pytest/vitest/jest reporters.
pub const PLUGIN_JSONL_NAME: &str = "fasttest-plugin.jsonl";

/// Parse plugin JSONL records (one JSON object per line). Returns
/// `None` when no `hello` record is present — the caller then
/// falls back to the structured artifact (JUnit/JSON) path
/// (VAL-PLUGIN-001). Malformed lines are skipped, never fatal.
pub fn plugin_jsonl_records(bytes: &[u8]) -> Option<Vec<serde_json::Value>> {
    let text = String::from_utf8_lossy(bytes);
    let mut records = Vec::new();
    let mut hello = false;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if v.get("type").and_then(serde_json::Value::as_str) == Some("hello") {
            hello = true;
        }
        records.push(v);
    }
    if hello { Some(records) } else { None }
}

/// Whether `bytes` (any artifact) contain a plugin `hello` record.
pub fn plugin_jsonl_has_hello(bytes: &[u8]) -> bool {
    plugin_jsonl_records(bytes).is_some()
}

/// The reporter-plugin artifact in a parse context, if present.
pub fn plugin_artifact(artifacts: &[ArtifactInput]) -> Option<&ArtifactInput> {
    artifacts
        .iter()
        .find(|a| a.name.ends_with(PLUGIN_JSONL_NAME) && !a.bytes.is_empty())
}

/// Whether any artifact in `artifacts` carries a plugin `hello`
/// (the service uses this for `DeriveInput.plugin_loaded`, V1).
pub fn plugin_loaded_from_artifacts(artifacts: &[ArtifactInput]) -> bool {
    match plugin_artifact(artifacts) {
        Some(art) => plugin_jsonl_has_hello(&art.bytes),
        None => false,
    }
}

impl ParseCtx {
    /// Minimal context: no root, no artifacts, unknown doctest truth.
    pub fn new(exit: ExitInfo, invocation: InvocationKind) -> Self {
        Self {
            artifacts: Vec::new(),
            exit,
            invocation,
            root: String::new(),
            doctest_capable: None,
        }
    }
}

/// Per-outcome tallies (CONTRACTS §2 `data.totals` shape).
///
/// `flaky` is an annotation, not an additional outcome: it counts
/// testcases whose final outcome is `Passed` but whose runner
/// recorded a failed earlier attempt (nextest `<flakyFailure>` /
/// `<flakyError>` / text `FLAKY`). Those testcases also count in
/// `passed`; `flaky` is what makes the candidate verdict
/// `PassedWithFlaky` (ADR-008 exit 1 by default, VAL-CORE-007).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestTotals {
    pub passed: u32,
    pub failed: u32,
    pub errored: u32,
    pub skipped: u32,
    pub flaky: u32,
    pub xfailed: u32,
    pub xpassed: u32,
    pub timeout: u32,
    pub not_run: u32,
}

impl TestTotals {
    /// Every recorded outcome.
    pub fn recorded(&self) -> u32 {
        self.passed
            + self.failed
            + self.errored
            + self.skipped
            + self.xfailed
            + self.xpassed
            + self.timeout
            + self.not_run
    }

    /// Outcomes that actually executed (V1 `tests_run`): skipped and
    /// not-run do not count as evidence the suite ran.
    pub fn executed(&self) -> u32 {
        self.passed + self.failed + self.errored + self.xfailed + self.xpassed + self.timeout
    }

    /// Failed + errored outcomes.
    pub fn failures(&self) -> u32 {
        self.failed + self.errored
    }

    pub fn add(&mut self, outcome: Outcome) {
        match outcome {
            Outcome::Passed => self.passed += 1,
            Outcome::Failed => self.failed += 1,
            Outcome::Errored => self.errored += 1,
            Outcome::Skipped => self.skipped += 1,
            Outcome::XFailed => self.xfailed += 1,
            Outcome::XPassed => self.xpassed += 1,
            Outcome::Timeout => self.timeout += 1,
            Outcome::NotRun => self.not_run += 1,
        }
    }

    pub fn add_totals(&mut self, other: &TestTotals) {
        self.passed += other.passed;
        self.failed += other.failed;
        self.errored += other.errored;
        self.skipped += other.skipped;
        self.flaky += other.flaky;
        self.xfailed += other.xfailed;
        self.xpassed += other.xpassed;
        self.timeout += other.timeout;
        self.not_run += other.not_run;
    }

    pub fn from_outcomes(outcomes: &[TestOutcomeRecord]) -> Self {
        let mut t = TestTotals::default();
        for o in outcomes {
            t.add(o.outcome);
        }
        t
    }
}

/// One test's observed outcome (persisted by the store for history).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestOutcomeRecord {
    pub test: TestId,
    pub outcome: Outcome,
    pub duration_ms: Option<u64>,
}

/// What a parser produced. `candidate_verdict` + `exit_agreement` +
/// `min_evidence` feed `RunStatus::derive` unchanged.
#[derive(Debug, Clone, PartialEq)]
pub struct ParseResult {
    pub diagnostics: Vec<Diagnostic>,
    pub outcomes: Vec<TestOutcomeRecord>,
    pub totals: TestTotals,
    pub candidate_verdict: Verdict,
    pub exit_agreement: ExitAgreement,
    pub min_evidence: Evidence,
    pub doctests_complete: bool,
    pub incomplete: bool,
    /// Machine-readable warning codes (`doctests_not_run`,
    /// `duplicate_test_names`, `parse_error`,
    /// `junit_missing_text_fallback`, `nameless_testcase_ignored`, …).
    pub warnings: Vec<String>,
    /// Warning-severity lint diagnostics (clippy) that are not errors.
    pub lint_warnings: u32,
}

impl ParseResult {
    /// V1 `tests_run`: executed tests.
    pub fn tests_run(&self) -> u32 {
        self.totals.executed()
    }

    /// Error-severity Build/Lint diagnostics (derive input).
    pub fn error_diagnostics(&self) -> u32 {
        self.diagnostics
            .iter()
            .filter(|d| {
                matches!(
                    d.origin,
                    crate::model::Origin::Build | crate::model::Origin::Lint
                )
            })
            .count() as u32
    }
}

/// Per-framework exit-code policy (ADR-021). `assess` maps the child
/// exit plus parsed facts to the candidate verdict and agreement the
/// adapter reports to `RunStatus::derive`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitPolicy {
    Cargo,
    Nextest,
    Igl,
    Junit,
    /// pytest 1/2/5 (ADR-021; usage errors exit 4 on pytest 9,
    /// verified live — see the pytest parser's code-2 overrides).
    Pytest,
    /// vitest: 0 pass, 1 fail (incl. collection and no-files;
    /// the parser maps the zero-test JSON case to `NoTests`).
    Vitest,
    /// tsc: 0 clean, 1 option errors, 2 diagnostics (verified live).
    Tsc,
    /// Generic/wrap: any non-zero exit fails; evidence is always
    /// heuristic so a pass can never verify (VAL-ADAPT1-007).
    Generic,
    /// eslint/ruff JSON linters: 0 = no error diagnostics
    /// (warnings may exist), 1 = error diagnostics present,
    /// anything else (config/usage crash) = Infra (live-verified:
    /// eslint 9.39.5 exits 2 on missing config, ruff 0.14.0 exits
    /// 2 on a malformed config).
    Lint,
}

/// Parsed facts the exit assessment needs.
#[derive(Debug, Clone, Copy, Default)]
pub struct ParsedFacts {
    /// Failed + errored test outcomes.
    pub failures: u32,
    /// Build/Lint/Collection error diagnostics.
    pub error_diagnostics: u32,
    /// Executed tests.
    pub tests_run: u32,
    /// The parse was truncated (e.g. malformed JUnit tail).
    pub incomplete: bool,
    /// Testcases whose final outcome is `Passed` but whose runner
    /// recorded a failed earlier attempt (nextest retries,
    /// VAL-CORE-007). A clean exit with retries hidden becomes
    /// `PassedWithFlaky`, never `Passed`.
    pub flaky: u32,
}

impl ExitPolicy {
    /// Map exit + facts to (candidate verdict, agreement).
    pub fn assess(
        self,
        exit: ExitInfo,
        invocation: InvocationKind,
        facts: ParsedFacts,
    ) -> (Verdict, ExitAgreement) {
        match exit {
            ExitInfo::TimedOut => (Verdict::Timeout, ExitAgreement::Agrees),
            ExitInfo::OutputLimit => (Verdict::OutputLimit, ExitAgreement::Agrees),
            ExitInfo::Cancelled => (Verdict::Interrupted, ExitAgreement::Agrees),
            ExitInfo::Signal(s) => (
                Verdict::Failed,
                ExitAgreement::Contradicts(crate::model::Contradiction::KilledByUnsentSignal {
                    signal: s,
                }),
            ),
            ExitInfo::Code(code) => self.assess_code(code, invocation, facts),
        }
    }

    fn assess_code(
        self,
        code: i32,
        invocation: InvocationKind,
        facts: ParsedFacts,
    ) -> (Verdict, ExitAgreement) {
        use crate::model::Contradiction;
        use ExitAgreement::{Agrees, Contradicts, Unknown};

        enum Kind {
            Pass,
            Fail,
            NoTests,
            BuildFail,
            SetupError,
            Interrupted,
            Infra,
        }
        let kind = match (self, code) {
            (_, 0) => Kind::Pass,
            (ExitPolicy::Cargo, 101) => Kind::Fail,
            (ExitPolicy::Nextest, 4) => Kind::NoTests,
            (ExitPolicy::Nextest, 100) => Kind::Fail,
            (ExitPolicy::Nextest, 101) => Kind::BuildFail,
            (ExitPolicy::Nextest, 102) => Kind::SetupError,
            (ExitPolicy::Nextest, 105) => Kind::Interrupted,
            // igl: test failures exit 101, compile/build failures 1.
            (ExitPolicy::Igl, 101 | 1) => Kind::Fail,
            (ExitPolicy::Junit, 1) => Kind::Fail,
            (ExitPolicy::Junit, 5) => Kind::NoTests,
            // pytest: 1 tests failed, 2 interrupted/collection,
            // 5 no tests collected (3 internal / 4 usage -> Infra).
            (ExitPolicy::Pytest, 1) => Kind::Fail,
            (ExitPolicy::Pytest, 2) => Kind::Interrupted,
            (ExitPolicy::Pytest, 5) => Kind::NoTests,
            (ExitPolicy::Vitest, 1) => Kind::Fail,
            // tsc: 1 option/config errors (still `error TS…`
            // diagnostics), 2 type errors (verified live).
            (ExitPolicy::Tsc, 1 | 2) => Kind::Fail,
            (ExitPolicy::Lint, 1) => Kind::Fail,
            (ExitPolicy::Generic, _) => Kind::Fail,
            _ => Kind::Infra,
        };
        let has_failures = facts.failures > 0 || facts.error_diagnostics > 0;
        match kind {
            Kind::Pass => {
                if has_failures {
                    (
                        Verdict::Failed,
                        Contradicts(Contradiction::ZeroExitWithParsedFailures),
                    )
                } else if invocation == InvocationKind::Test && facts.flaky > 0 {
                    // Runner retries hid a failure (VAL-CORE-007): the
                    // run is never a clean pass. `PassedWithFlaky`
                    // exits 1 by default and 0 only under
                    // `--flaky pass`, and V1 requires `Passed`, so it
                    // is never `verified`. A retry-hidden failure
                    // outranks an incomplete parse (1 > 5).
                    (Verdict::PassedWithFlaky, Agrees)
                } else if invocation == InvocationKind::Test && facts.tests_run == 0 {
                    (Verdict::NoTests, Agrees)
                } else if facts.incomplete {
                    (Verdict::Unparsed, Unknown)
                } else {
                    (Verdict::Passed, Agrees)
                }
            }
            Kind::Fail | Kind::BuildFail => {
                if has_failures {
                    (Verdict::Failed, Agrees)
                } else {
                    (
                        Verdict::Failed,
                        Contradicts(Contradiction::NonZeroExitWithoutParsedFailures),
                    )
                }
            }
            Kind::NoTests => (Verdict::NoTests, Agrees),
            Kind::SetupError | Kind::Infra => (Verdict::InfraError, Unknown),
            Kind::Interrupted => (Verdict::Interrupted, Agrees),
        }
    }
}

/// The pure parser half of an adapter (ARCHITECTURE §4).
pub trait Parser: Sync {
    fn framework(&self) -> Framework;
    fn parse(&self, stdout: &mut dyn Read, stderr: &mut dyn Read, ctx: &ParseCtx) -> ParseResult;
    fn exit_policy(&self) -> ExitPolicy;
}

/// Static parser registry for the Tier-1 and Tier-2 runners plus
/// the shared JUnit parser (not a selectable runner, CONTRACTS §3).
pub fn parsers() -> [&'static dyn Parser; 17] {
    construction()
}

fn construction() -> [&'static dyn Parser; 17] {
    // Statics so `parsers()` can return trait objects without leaking.
    static CARGO: CargoParser = CargoParser;
    static NEXTTEST: NextestParser = NextestParser;
    static IGL: IglParser = IglParser;
    static JUNIT: JunitParser = JunitParser;
    static PYTEST: PytestParser = PytestParser;
    static VITEST: VitestParser = VitestParser;
    static TSC: TscParser = TscParser;
    static GENERIC: GenericParser = GenericParser;
    static GO: GoParser = GoParser;
    static JEST: JestParser = JestParser;
    static ESLINT: EslintParser = EslintParser;
    static RUFF: RuffParser = RuffParser;
    static CLIPPY: ClippyParser = ClippyParser;
    static MAVEN: MavenParser = MavenParser;
    static GRADLE: GradleParser = GradleParser;
    static DOTNET: DotnetParser = DotnetParser;
    static PLAYWRIGHT: PlaywrightParser = PlaywrightParser;
    [
        &CARGO,
        &NEXTTEST,
        &IGL,
        &PYTEST,
        &VITEST,
        &TSC,
        &GENERIC,
        &JUNIT,
        &GO,
        &JEST,
        &ESLINT,
        &RUFF,
        &CLIPPY,
        &MAVEN,
        &GRADLE,
        &DOTNET,
        &PLAYWRIGHT,
    ]
}

/// Append the synthetic group diagnostic for an exit/parse
/// contradiction (VAL-ADAPT2-006; the service-level rule from
/// `Contradiction`'s docs): a non-zero exit with no parsed
/// failures gets a `nonzero_exit_without_parsed_failures`
/// harness diagnostic carrying the stderr tail; a kill by a
/// signal fasttest did not send gets a `crash` diagnostic with
/// the possible-OOM hint. Zero-exit-with-failures needs no
/// synthetic group (the parsed failures are the groups).
///
/// A parse that already produced a failure-bearing diagnostic
/// (Test/Build/Lint/Collection origin, e.g. the generic/wrap
/// heuristic lines) needs no synthetic group: the failure is already
/// addressable, and inventing a second one would double-count it.
/// Harness diagnostics (parse errors) are not failures, so a
/// contradiction there still gets its group.
pub fn synthesize_contradictions(result: &mut ParseResult, stderr_tail: &str) {
    use crate::model::{Contradiction, DiagKind, Origin};
    let has_failure_diagnostic = result
        .diagnostics
        .iter()
        .any(|d| !matches!(d.origin, Origin::Harness));
    let tail: String = {
        let t = stderr_tail.trim_end();
        let start = t.len().saturating_sub(2000);
        let mut s = start;
        while s < t.len() && !t.is_char_boundary(s) {
            s += 1;
        }
        t[s..].to_owned()
    };
    let headline = stderr_headline(&tail);
    let synth = match &result.exit_agreement {
        ExitAgreement::Contradicts(Contradiction::NonZeroExitWithoutParsedFailures)
            if !has_failure_diagnostic =>
        {
            Some(Diagnostic {
                origin: Origin::Harness,
                kind: DiagKind::ParseError,
                test: None,
                error_type: Some("nonzero_exit_without_parsed_failures".to_owned()),
                message: cap_message(if tail.is_empty() {
                    "nonzero exit without parsed failures".to_owned()
                } else if tail.trim() == headline {
                    format!(
                        "nonzero exit without parsed failures; stderr tail: {headline}{}",
                        missing_tool_hint(&tail)
                    )
                } else {
                    format!(
                        "nonzero exit without parsed failures; stderr tail: {headline}{}\n{tail}",
                        missing_tool_hint(&tail)
                    )
                }),
                site: None,
                frames: Vec::new(),
                raw_span: None,
                evidence: common::parsed_evidence(),
            })
        }
        ExitAgreement::Contradicts(Contradiction::KilledByUnsentSignal { signal }) => {
            Some(Diagnostic {
                origin: Origin::Crash,
                kind: DiagKind::Crash,
                test: None,
                error_type: Some("crash".to_owned()),
                message: cap_message(if tail.is_empty() {
                    format!("killed by signal {signal} not sent by fasttest (possible OOM)")
                } else if tail.trim() == headline {
                    format!(
                        "killed by signal {signal} not sent by fasttest (possible OOM); stderr tail: {headline}"
                    )
                } else {
                    format!(
                        "killed by signal {signal} not sent by fasttest (possible OOM); stderr tail: {headline}\n{tail}"
                    )
                }),
                site: None,
                frames: Vec::new(),
                raw_span: None,
                evidence: common::parsed_evidence(),
            })
        }
        _ => None,
    };
    if let Some(d) = synth {
        let already = result
            .diagnostics
            .iter()
            .any(|x| x.error_type == d.error_type && x.origin == d.origin);
        if !already {
            result.diagnostics.push(d);
            result.min_evidence = result.min_evidence.min(Evidence::Parsed);
        }
    }
}

/// Tail for a synthetic contradiction diagnostic: stderr, or stdout
/// when stderr is blank (yarn, eslint, pytest and CI wrappers print
/// their failure on stdout).
pub fn failure_tail(stdout: &[u8], stderr: &[u8], max: usize) -> String {
    if stderr.iter().all(u8::is_ascii_whitespace) {
        stderr_tail(stdout, max)
    } else {
        stderr_tail(stderr, max)
    }
}

/// Last `max` bytes of `bytes` as lossy text (stderr tails for
/// synthetic contradiction diagnostics).
pub fn stderr_tail(bytes: &[u8], max: usize) -> String {
    let start = bytes.len().saturating_sub(max);
    String::from_utf8_lossy(&bytes[start..]).into_owned()
}

/// Extract a single-line headline from a stderr tail so CLI renderers
/// that display only the first line of `Diagnostic.message` still show
/// the actionable error (preferring an `error:`/`fatal:`/`panic:` line,
/// falling back to the last non-empty line).
/// One plain-words line when the runner itself is not installed for
/// the interpreter that launched it, so an agent stops debugging the
/// repo (round-1 A/B: 6 calls spent on `No module named '_pytest'`).
fn missing_tool_hint(tail: &str) -> &'static str {
    if tail.contains("No module named '_pytest'") || tail.contains("No module named 'pytest'") {
        " (pytest is not installed for this interpreter: the test run never started; \
         run `fasttest <python-with-pytest> -m pytest`, e.g. `fasttest .venv/bin/python -m pytest`)"
    } else {
        ""
    }
}

fn stderr_headline(tail: &str) -> &str {
    let mut last_non_empty = "";
    let mut preferred: Option<&str> = None;
    for line in tail.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        last_non_empty = t;
        let lower = t.to_ascii_lowercase();
        if lower.starts_with("error:")
            || lower.starts_with("fatal:")
            || lower.contains("panic:")
            || lower.starts_with("go: ")
        {
            preferred = Some(t);
        }
    }
    preferred.unwrap_or(last_non_empty)
}

/// Retried-then-passed guard (VAL-CORE-007, false-green stop rule).
///
/// A Test invocation whose runner retries hid a failure must never
/// reach `RunStatus::derive` as a clean `Passed`: it becomes
/// `PassedWithFlaky`, which V1 never verifies and which exits 1 by
/// default (`--flaky pass` is the only opt-out). Every other
/// candidate is untouched — `Failed`/`Timeout`/contradictions already
/// outrank flakiness, and `PassedWithFlaky` is returned unchanged so
/// the caller can apply this unconditionally after parsing.
pub fn candidate_with_flaky(
    verdict: Verdict,
    totals: &TestTotals,
    invocation: InvocationKind,
) -> Verdict {
    if invocation == InvocationKind::Test
        && totals.flaky > 0
        && matches!(verdict, Verdict::Passed | Verdict::PassedWithFlaky)
    {
        Verdict::PassedWithFlaky
    } else {
        verdict
    }
}

/// Flatten a `ParseResult` into the `derive` inputs that do not
/// depend on scope/modifiers (service fills the rest).
pub fn facts_of(result: &ParseResult) -> ParsedFacts {
    ParsedFacts {
        failures: result.totals.failures(),
        error_diagnostics: result.error_diagnostics(),
        tests_run: result.tests_run(),
        incomplete: result.incomplete,
        flaky: result.totals.flaky,
    }
}

/// Merge a doctest phase result into a primary result (nextest
/// `verify`: primary run + `cargo test --doc`). Totals, outcomes and
/// diagnostics concatenate; the candidate verdict becomes `Failed`
/// when either side failed, `NoTests` when neither ran anything,
/// `PassedWithFlaky` when either side hid a failure behind retries
/// (VAL-CORE-007), otherwise `Passed`. `doctests_not_run` is dropped
/// once the phase ran; agreement keeps the worst of the two sides.
pub fn merge_doctest_results(mut primary: ParseResult, doctest: ParseResult) -> ParseResult {
    use ExitAgreement::{Agrees, Contradicts, Unknown};
    primary.totals.add_totals(&doctest.totals);
    primary.outcomes.extend(doctest.outcomes);
    primary.diagnostics.extend(doctest.diagnostics);
    primary.lint_warnings += doctest.lint_warnings;
    primary.min_evidence = primary.min_evidence.min(doctest.min_evidence);
    primary.incomplete = primary.incomplete || doctest.incomplete;
    primary.warnings.retain(|w| w != "doctests_not_run");
    for w in &doctest.warnings {
        if !primary.warnings.contains(w) {
            primary.warnings.push(w.clone());
        }
    }
    let doctest_executed = doctest.totals.executed() > 0;
    primary.doctests_complete =
        primary.doctests_complete || doctest_executed || doctest.doctests_complete;
    primary.exit_agreement = match (primary.exit_agreement, doctest.exit_agreement) {
        (Contradicts(c), _) => Contradicts(c),
        (_, Contradicts(c)) => Contradicts(c),
        (Unknown, _) | (_, Unknown) => {
            if primary.candidate_verdict == Verdict::Passed
                && doctest.candidate_verdict == Verdict::Passed
            {
                Unknown
            } else {
                Agrees
            }
        }
        _ => Agrees,
    };
    let either_failed = primary.candidate_verdict == Verdict::Failed
        || doctest.candidate_verdict == Verdict::Failed
        || primary.totals.failures() > 0
        || primary.error_diagnostics() > 0;
    let either_flaky = primary.candidate_verdict == Verdict::PassedWithFlaky
        || doctest.candidate_verdict == Verdict::PassedWithFlaky
        || primary.totals.flaky > 0
        || doctest.totals.flaky > 0;
    primary.candidate_verdict = if either_failed {
        Verdict::Failed
    } else if primary.totals.executed() == 0
        && matches!(
            primary.candidate_verdict,
            Verdict::NoTests | Verdict::Unparsed
        )
    {
        primary.candidate_verdict
    } else if matches!(
        doctest.candidate_verdict,
        Verdict::Timeout | Verdict::Interrupted | Verdict::OutputLimit
    ) {
        doctest.candidate_verdict
    } else if matches!(
        primary.candidate_verdict,
        Verdict::Timeout | Verdict::Interrupted | Verdict::OutputLimit
    ) {
        primary.candidate_verdict
    } else if either_flaky {
        // A retry-hidden failure survives the doctest merge
        // (VAL-CORE-007): the added doctest phase must not launder
        // `PassedWithFlaky` back into a clean `Passed`.
        Verdict::PassedWithFlaky
    } else {
        Verdict::Passed
    };
    primary
}

/// Read a whole stream, lossy-bounded. Returns (bytes, over_cap).
pub fn read_stream_bounded(r: &mut dyn Read) -> (Vec<u8>, bool) {
    let mut buf = Vec::new();
    let mut limited = r.take(MAX_STREAM_BYTES + 1);
    let mut chunk = [0u8; 8192];
    loop {
        match limited.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(_) => break,
        }
    }
    let over = buf.len() as u64 > MAX_STREAM_BYTES;
    if over {
        buf.truncate(MAX_STREAM_BYTES as usize);
    }
    (buf, over)
}

/// Split raw bytes into lines without assuming UTF-8 (lossy per
/// line). Returns (line_text, byte_start, byte_end_excluding_newline)
/// per line, so `RawSpan`s stay byte-accurate even when a line
/// contains non-UTF-8 bytes (VAL-ADAPT1-011).
pub fn split_lines_lossy(bytes: &[u8]) -> Vec<(String, u64, u64)> {
    let mut out = Vec::new();
    let mut start = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            let line = String::from_utf8_lossy(&bytes[start..i]);
            out.push((line.into_owned(), start as u64, i as u64));
            start = i + 1;
        }
    }
    if start < bytes.len() {
        let line = String::from_utf8_lossy(&bytes[start..]);
        out.push((line.into_owned(), start as u64, bytes.len() as u64));
    }
    out
}

/// Truncate a message to the parser cap on a char boundary.
pub fn cap_message(mut s: String) -> String {
    if s.len() > MAX_MESSAGE_BYTES {
        let mut end = MAX_MESSAGE_BYTES;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
    }
    s
}

/// Deduplicate warning codes preserving order.
pub fn push_warning(warnings: &mut Vec<String>, code: &str) {
    if !warnings.iter().any(|w| w == code) {
        warnings.push(code.to_owned());
    }
}

/// Minimum evidence over diagnostics, or `fallback` when empty.
pub fn min_evidence_of(diags: &[Diagnostic], fallback: Evidence) -> Evidence {
    let mut m = fallback;
    for d in diags {
        m = m.min(d.evidence.minimum());
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Contradiction;

    #[test]
    fn synthesize_contradictions_puts_stderr_headline_on_first_line() {
        let mut res = ParseResult {
            diagnostics: Vec::new(),
            outcomes: Vec::new(),
            totals: TestTotals::default(),
            candidate_verdict: Verdict::Failed,
            exit_agreement: ExitAgreement::Contradicts(
                Contradiction::NonZeroExitWithoutParsedFailures,
            ),
            min_evidence: Evidence::Structured,
            doctests_complete: true,
            incomplete: false,
            warnings: Vec::new(),
            lint_warnings: 0,
        };
        let stderr = "warning: failed to write cache\nerror: failed to open `/home/x/.cargo/a.crate`\nCaused by:\n  Read-only file system (os error 30)\n";
        synthesize_contradictions(&mut res, stderr);
        assert_eq!(res.diagnostics.len(), 1);
        let first_line = res.diagnostics[0].message.lines().next().unwrap_or("");
        assert!(
            first_line.contains("error: failed to open"),
            "first line must contain actionable stderr headline, got: {first_line:?}"
        );
    }

    #[test]
    fn missing_pytest_gets_a_plain_hint() {
        let tail = "Traceback (most recent call last):\n  from _pytest.config import x\nModuleNotFoundError: No module named '_pytest'\n";
        assert!(missing_tool_hint(tail).contains("pytest is not installed"));
        assert_eq!(missing_tool_hint("AssertionError: 1 != 2"), "");
    }
}
