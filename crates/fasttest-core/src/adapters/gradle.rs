//! Gradle parser (VAL-ADAPT2-001): JUnit XML
//! (`build/test-results/test/TEST-*.xml`, discovered fresh by
//! glob in the supervisor) through the shared JUnit reader;
//! console-text fallback for build/compile failures and kills.

use std::io::Read;

use crate::adapters::junit_fw::{JunitFwKind, parse_junit_fw};
use crate::adapters::{ExitPolicy, ParseCtx, ParseResult};
use crate::model::{Ecosystem, Framework};

/// The Gradle parser.
#[derive(Debug, Default)]
pub struct GradleParser;

impl crate::adapters::Parser for GradleParser {
    fn framework(&self) -> Framework {
        Framework::Gradle
    }

    fn exit_policy(&self) -> ExitPolicy {
        ExitPolicy::Junit
    }

    fn parse(&self, stdout: &mut dyn Read, stderr: &mut dyn Read, ctx: &ParseCtx) -> ParseResult {
        parse_junit_fw(
            JunitFwKind::Gradle,
            Framework::Gradle,
            Ecosystem::Jvm,
            stdout,
            stderr,
            ctx,
        )
    }
}
