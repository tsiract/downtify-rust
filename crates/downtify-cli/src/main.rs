//! The `downtify` command-line interface.
//!
//! `web` runs the server; `auth-reset` and `db-migrate` are the operator
//! utilities. Account persistence and schema migration are later slices, so the
//! two utilities do the real part they can today: report where the credential
//! comes from, and create and report the volumes.

use clap::{Parser, Subcommand};

use downtify_core::config;
use downtify_core::env::Paths;

/// The command-line surface.
#[derive(Debug, Parser)]
#[command(
    name = "downtify",
    version = config::app::VERSION,
    about = config::app::DESCRIPTION
)]
struct Cli {
    /// The command to run; defaults to `web`.
    #[command(subcommand)]
    command: Option<Command>,
}

/// Every subcommand.
#[derive(Debug, Subcommand)]
enum Command {
    /// Run the HTTP + WebSocket server.
    Web {
        /// The port to listen on (overrides the environment and the saved setting).
        #[arg(long)]
        port: Option<u16>,
        /// The interface to bind (default `0.0.0.0`).
        #[arg(long)]
        host: Option<String>,
    },
    /// Print an admin password to export as `DOWNTIFY_ADMIN_PASSWORD`.
    AuthReset {
        /// Use this password instead of generating a new one.
        #[arg(long)]
        password: Option<String>,
    },
    /// Create the volumes and report the resolved paths.
    DbMigrate,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    match cli.command.unwrap_or(Command::Web {
        port: None,
        host: None,
    }) {
        Command::Web { port, host } => downtify_server::serve(port, host).await,
        Command::AuthReset { password } => {
            let password = password.unwrap_or_else(|| downtify_server::auth::random_token(24));
            println!("{password}");
            eprintln!("Set this as DOWNTIFY_ADMIN_PASSWORD before starting the server.");
            Ok(())
        }
        Command::DbMigrate => {
            let paths = Paths::from_env();
            paths.ensure_created()?;
            println!("download dir: {}", paths.download_dir.display());
            println!("data dir:     {}", paths.database_dir.display());
            Ok(())
        }
    }
}
