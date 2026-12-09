mod cli;
mod config;
mod mcp;
mod select;
mod service;

fn main() {
    let _ = (
        cli::MODULE,
        config::MODULE,
        mcp::MODULE,
        select::MODULE,
        service::MODULE,
    );
}
