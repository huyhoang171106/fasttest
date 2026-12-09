//! Clippy parser (VAL-ADAPT2-001): `cargo clippy
//! --message-format=json` shares the cargo compiler-message
//! stream with `cargo build/check` — warning-severity clippy
//! lints count as `lint_warnings`, error-severity diagnostics
//! (including `-D warnings` promotions, exit 101) are Lint
//! errors. This parser delegates to the cargo parser verbatim
//! and only re-labels the framework provenance, so `--runner
//! clippy` and `cargo clippy` can never diverge.

use std::io::Read;

use crate::adapters::cargo::CargoParser;
use crate::adapters::{ExitPolicy, ParseCtx, ParseResult};
use crate::model::Framework;

/// The clippy parser (cargo clippy JSON stream).
#[derive(Debug, Default)]
pub struct ClippyParser;

impl crate::adapters::Parser for ClippyParser {
    fn framework(&self) -> Framework {
        Framework::Clippy
    }

    fn exit_policy(&self) -> ExitPolicy {
        ExitPolicy::Cargo
    }

    fn parse(&self, stdout: &mut dyn Read, stderr: &mut dyn Read, ctx: &ParseCtx) -> ParseResult {
        CargoParser.parse(stdout, stderr, ctx)
    }
}
