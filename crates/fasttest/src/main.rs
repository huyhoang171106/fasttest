// The detect/rerun/allowlist surface is exercised by unit tests
// and consumed by the CLI/MCP features; the bin target alone does
// not reach it yet.
#[allow(dead_code)]
mod adapters;
mod cli;
mod config;
mod mcp;
mod select;
mod service;

fn main() {
    let _ = (config::MODULE, mcp::MODULE, select::MODULE);
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    std::process::exit(cli::main_entry(args));
}
