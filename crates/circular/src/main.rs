//! `circular`: the server and, from plan 12, the command line (D50).

use std::path::PathBuf;

use circular_server::config::ServerConfig;
use circular_server::db::{self, Migrator};
use circular_server::error::ServerError;
use circular_server::http::{AppState, WebAssets};
use clap::{Parser, Subcommand};
use miette::Result;
use sea_orm::SqlxPostgresConnector;
use sea_orm_migration::MigratorTrait;
use sqlx::postgres::PgPoolOptions;
use tokio_util::sync::CancellationToken;

#[derive(Parser)]
#[command(name = "circular", version, about = "A Linear-style front end for GitHub issues")]
struct Cli {
    /// The server's configuration file.
    #[arg(long, global = true, env = "CIRCULAR_CONFIG", default_value = "circular.toml")]
    config: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Runs migrations, then serves the API, sync and the watch hub.
    Serve {
        /// Serves the GUI from this directory, read on each request, instead of the bundle built
        /// into the binary: `just dev` points it at `dist-dev/`.
        #[arg(long, env = "CIRCULAR_WEB_DIR")]
        web_dir: Option<PathBuf>,
    },
    /// Manages the database schema. Uses the config's database_url, else DATABASE_URL.
    Migrate {
        #[command(subcommand)]
        step: Option<Migrate>,
    },
    /// Server key management.
    Auth {
        #[command(subcommand)]
        command: AuthCommand,
    },
}

#[derive(Subcommand, Clone, Copy)]
enum Migrate {
    /// Applies every pending migration (the default).
    Up,
    /// Rolls back the last `n` migrations.
    Down {
        #[arg(default_value_t = 1)]
        n: u32,
    },
    /// Lists migrations and whether each is applied.
    Status,
}

#[derive(Subcommand)]
enum AuthCommand {
    /// Writes `session.key` and `data.key` into `dir`, mode 0600 (plan 03 §2).
    Init {
        dir: PathBuf,
        /// Replaces existing keys, which ends every session and loses every stored token.
        #[arg(long)]
        force: bool,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,sqlx=warn".into()),
        )
        .init();
    let cli = Cli::parse();
    match cli.command {
        Command::Serve { web_dir } => serve(&cli.config, web_dir).await?,
        Command::Migrate { step } => migrate(&cli.config, step.unwrap_or(Migrate::Up)).await?,
        Command::Auth {
            command: AuthCommand::Init { dir, force },
        } => {
            let (session, data) = circular_auth::init(&dir, force)?;
            println!("wrote {} and {}", session.display(), data.display());
        }
    }
    Ok(())
}

async fn serve(path: &PathBuf, web_dir: Option<PathBuf>) -> Result<()> {
    let mut config = ServerConfig::load(path)?;
    // As `DATABASE_URL` stands in for the database: the dev shell points this at the pinned
    // model, so a local server searches by meaning without naming it in its config.
    if config.search.model_dir.is_none() {
        config.search.model_dir = std::env::var_os("CIRCULAR_MODEL_DIR").map(PathBuf::from);
    }
    let pool = PgPoolOptions::new()
        .max_connections(32)
        .connect(&config.database_url()?)
        .await
        .map_err(ServerError::from)?;
    db::migrate(&pool).await?;
    let mut state = AppState::from_config(pool, &config)?;
    if let Some(dir) = web_dir {
        tracing::info!(dir = %dir.display(), "serving the GUI from a directory");
        state = state.with_web(WebAssets::Dir(dir));
    }
    let listener = tokio::net::TcpListener::bind(config.listen)
        .await
        .map_err(ServerError::from)?;
    tracing::info!(listen = %config.listen, "serving");
    let shutdown = CancellationToken::new();
    let stop = shutdown.clone();
    tokio::spawn(async move {
        signal().await;
        tracing::info!("shutting down");
        stop.cancel();
    });
    state.run(listener, shutdown).await?;
    Ok(())
}

/// Resolves on Ctrl-C or SIGTERM.
async fn signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending().await,
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {}
        () = term => {}
    }
}

async fn migrate(path: &PathBuf, step: Migrate) -> Result<()> {
    // The file is optional here: DATABASE_URL alone is enough to migrate.
    let url = match ServerConfig::load(path) {
        Ok(config) => config.database_url()?,
        Err(_) if !path.exists() => std::env::var("DATABASE_URL")
            .map_err(|_| ServerError::Config("set DATABASE_URL or pass --config".into()))?,
        Err(e) => return Err(e.into()),
    };
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&url)
        .await
        .map_err(ServerError::from)?;
    let conn = SqlxPostgresConnector::from_sqlx_postgres_pool(pool);
    match step {
        Migrate::Up => Migrator::up(&conn, None).await,
        Migrate::Down { n } => Migrator::down(&conn, Some(n)).await,
        Migrate::Status => Migrator::status(&conn).await,
    }
    .map_err(ServerError::Migration)?;
    Ok(())
}
