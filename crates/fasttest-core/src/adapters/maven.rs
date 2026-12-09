//! Maven parser (VAL-ADAPT2-001): surefire JUnit XML
//! (`target/surefire-reports/TEST-*.xml`, discovered fresh by
//! glob in the supervisor) through the shared JUnit reader;
//! console-text fallback for compile failures and kills.

use std::io::Read;

use crate::adapters::junit_fw::{JunitFwKind, parse_junit_fw};
use crate::adapters::{ExitPolicy, ParseCtx, ParseResult};
use crate::model::{Ecosystem, Framework};

/// The Maven parser.
#[derive(Debug, Default)]
pub struct MavenParser;

impl crate::adapters::Parser for MavenParser {
    fn framework(&self) -> Framework {
        Framework::Maven
    }

    fn exit_policy(&self) -> ExitPolicy {
        ExitPolicy::Junit
    }

    fn parse(&self, stdout: &mut dyn Read, stderr: &mut dyn Read, ctx: &ParseCtx) -> ParseResult {
        parse_junit_fw(
            JunitFwKind::Maven,
            Framework::Maven,
            Ecosystem::Jvm,
            stdout,
            stderr,
            ctx,
        )
    }
}
