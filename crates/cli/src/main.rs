//! Unified native Rust CLI & stdio MCP server binary (`bilibili-crawler`).

use std::process::ExitCode;

use bilibili_crawler_cli::{cli, logging};

#[tokio::main]
async fn main() -> ExitCode {
    logging::init_logging();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = cli::run_cli(args).await;
    ExitCode::from((code.clamp(0, 255)) as u8)
}
