//! Playwright parser (VAL-ADAPT2-001): the junit reporter's
//! XML (`PLAYWRIGHT_JUNIT_OUTPUT_NAME`, injected by the bin
//! adapter into the run dir; a user `--reporter` collision
//! falls back to list-reporter text). Zero tests in a clean
//! report -> `NoTests` even though playwright exits 1.

use std::io::Read;

use crate::adapters::junit_fw::{JunitFwKind, parse_junit_fw};
use crate::adapters::{ExitPolicy, ParseCtx, ParseResult};
use crate::model::{Ecosystem, Framework};

/// The playwright parser.
#[derive(Debug, Default)]
pub struct PlaywrightParser;

impl crate::adapters::Parser for PlaywrightParser {
    fn framework(&self) -> Framework {
        Framework::Playwright
    }

    fn exit_policy(&self) -> ExitPolicy {
        ExitPolicy::Junit
    }

    fn parse(&self, stdout: &mut dyn Read, stderr: &mut dyn Read, ctx: &ParseCtx) -> ParseResult {
        parse_junit_fw(
            JunitFwKind::Playwright,
            Framework::Playwright,
            Ecosystem::Js,
            stdout,
            stderr,
            ctx,
        )
    }
}
