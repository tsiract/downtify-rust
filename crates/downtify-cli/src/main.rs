//! The `downtify` command-line interface.
//!
//! `web` runs the server; `auth-reset`, `db-migrate` and `trash-worker` are the
//! operator utilities. Account persistence and schema migration are later
//! slices, so `auth-reset` reports where the credential comes from and
//! `db-migrate` creates and reports the volumes. `trash-worker` is the
//! bounded filesystem worker the external trash mode runs on its own
//! (`downtify.library.trash_worker`), with the auth store read only to
//! recheck administrator rights.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use clap::{Parser, Subcommand};
use serde_json::{Value as Json, json};

use downtify_core::config;
use downtify_core::env::Paths;
use downtify_db::{Backend, DatabaseSettings, Db, StoreGroup, Value};
use downtify_library::trash::{LibraryTrash, ProcessOutcome, WorkerMode, trash_from_config};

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
    /// Run the bounded trash worker outside the server (external mode).
    TrashWorker {
        /// The JSON file naming the covered roots (`DOWNTIFY_TRASH_CONFIG`).
        #[arg(long)]
        config: PathBuf,
        /// The data directory holding the library and auth store groups
        /// (default `DATABASE_DIR` or `/data`).
        #[arg(long = "data-dir")]
        data_dir: Option<PathBuf>,
        /// How many operations one pass takes on (default 5, clamped 1..20).
        #[arg(long, default_value_t = 5)]
        limit: usize,
        /// A journal item id to leave alone (repeatable).
        #[arg(long = "skip-id")]
        skip_ids: Vec<String>,
    },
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
        Command::TrashWorker {
            config,
            data_dir,
            limit,
            skip_ids,
        } => run_trash_worker(&config, data_dir, limit, skip_ids).await,
    }
}

/// One bounded pass of the external trash worker (`trash_worker.py`).
///
/// The backend comes from the environment exactly as the server reads it
/// (DATA-00-1): a PostgreSQL URL turns PostgreSQL on and the store groups live
/// under `--data-dir`; otherwise the embedded SQLite files under `--data-dir`
/// are used and must already exist.
async fn run_trash_worker(
    config: &Path,
    data_dir: Option<PathBuf>,
    limit: usize,
    skip_ids: Vec<String>,
) -> anyhow::Result<()> {
    let data_dir = resolve_data_dir(data_dir);
    let settings = DatabaseSettings::resolve(data_dir.clone(), |key| std::env::var(key).ok())?;
    let db = Db::new(settings);
    if db.backend() == Backend::Sqlite {
        // The files must already exist: opening the pool would create them
        // otherwise, turning a misconfiguration into an empty library
        // (`trash_worker.py:required_database_unavailable`).
        require_sqlite_file(StoreGroup::Library, &data_dir)?;
        require_sqlite_file(StoreGroup::Auth, &data_dir)?;
    }
    let store = trash_from_config(config, db.clone())?;
    note_if_embedded(&store);
    let admins = admin_ids(&db).await?;
    let authorized = move |user_id: i64| admins.contains(&user_id);
    let skip: HashSet<String> = skip_ids.into_iter().collect();
    let rows = store
        .process(limit.clamp(1, 20), &authorized, &skip)
        .await?;
    println!("{}", summary(&rows));
    Ok(())
}

/// The data directory: the flag wins, then `DATABASE_DIR`, then `/data`.
fn resolve_data_dir(explicit: Option<PathBuf>) -> PathBuf {
    if let Some(dir) = explicit {
        return dir;
    }
    if let Some(dir) = std::env::var("DATABASE_DIR")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
    {
        return PathBuf::from(dir);
    }
    PathBuf::from(config::storage::DATA_DIR)
}

/// Refuse a missing SQLite store group (`required_database_unavailable`).
fn require_sqlite_file(group: StoreGroup, data_dir: &Path) -> anyhow::Result<()> {
    if !group.sqlite_path(data_dir).is_file() {
        anyhow::bail!("required_database_unavailable");
    }
    Ok(())
}

/// The ids of the accounts that are still admins, read once per pass.
///
/// Python rechecks each user through a read-only auth connection as the pass
/// runs; reading the set once is equivalent for one bounded pass and matches
/// the embedded worker (`routes::trash::admin_ids`).
async fn admin_ids(db: &Db) -> anyhow::Result<HashSet<i64>> {
    let conn = db.conn(StoreGroup::Auth).await?;
    let rows = conn
        .fetch_all(
            "SELECT id FROM users WHERE role = ?",
            &[Value::text("admin")],
        )
        .await?;
    let mut ids = HashSet::new();
    for row in &rows {
        ids.insert(row.i64("id")?);
    }
    Ok(ids)
}

/// Warn (on stderr) when the configuration still runs the worker in the server.
fn note_if_embedded(store: &LibraryTrash) {
    if store.worker() != WorkerMode::External {
        eprintln!(
            "note: this configuration runs the worker inside the server; \
             set \"worker\": \"external\" to run it here instead"
        );
    }
}

/// The `{processed, succeeded, failed}` summary (`trash_worker.py:_summary`).
fn summary(rows: &[ProcessOutcome]) -> Json {
    json!({
        "processed": rows.len(),
        "succeeded": rows.iter().filter(|row| row.ok).count(),
        "failed": rows.iter().filter(|row| !row.ok).count(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use downtify_db::AuthStore;

    fn base(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "downtify-cli-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::canonicalize(&dir).unwrap()
    }

    #[test]
    fn the_data_dir_flag_wins() {
        let explicit = PathBuf::from("/some/data");
        assert_eq!(resolve_data_dir(Some(explicit.clone())), explicit);
    }

    #[test]
    fn the_summary_counts_processed_succeeded_and_failed() {
        let rows = vec![
            ProcessOutcome {
                id: "a".to_string(),
                ok: true,
                error: None,
            },
            ProcessOutcome {
                id: "b".to_string(),
                ok: false,
                error: Some("trash_file_missing".to_string()),
            },
        ];
        let value = summary(&rows);
        assert_eq!(value["processed"], 2);
        assert_eq!(value["succeeded"], 1);
        assert_eq!(value["failed"], 1);
    }

    // Mirrors `tests/pg/test_trash_worker_pg.py::test_authorizer_on_sqlite_file`:
    // the recheck admits a live admin, refuses a plain user and a missing id.
    #[tokio::test]
    async fn the_admin_set_holds_the_admins_only() {
        let dir = base("admins");
        let db = Db::new(DatabaseSettings::resolve(dir.clone(), |_| None).unwrap());
        let auth = AuthStore::new(db.clone());
        auth.ensure_schema().await.unwrap();
        let boss = auth.create("boss", "sup3r-secret", "admin").await.unwrap();
        let plain = auth.create("plain", "sup3r-secret", "user").await.unwrap();

        let admins = admin_ids(&db).await.unwrap();
        assert!(admins.contains(&boss.id));
        assert!(!admins.contains(&plain.id));
        assert!(!admins.contains(&999_999));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
