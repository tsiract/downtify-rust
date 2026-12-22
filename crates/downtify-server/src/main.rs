//! The `downtify-server` binary.
//!
//! A thin wrapper over [`downtify_server::serve`]: it parses `--port`/`--host`
//! and hands them to the boot routine. The richer command surface lives in the
//! `downtify-cli` crate.

use clap::Parser;

/// Command-line overrides for the standalone server.
#[derive(Debug, Parser)]
#[command(name = "downtify-server", version = downtify_core::config::app::VERSION)]
struct Cli {
    /// The port to listen on (overrides the environment and the saved setting).
    #[arg(long)]
    port: Option<u16>,
    /// The interface to bind (default `0.0.0.0`).
    #[arg(long)]
    host: Option<String>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    downtify_server::serve(cli.port, cli.host).await
}
