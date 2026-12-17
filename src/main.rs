use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use ledger::{backfill, config, database, http};
use tokio::net::TcpListener;

#[derive(Parser)]
#[command(version, about = "The Please Behave ledger")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Apply the embedded database migrations and exit
    Migrate,
    /// Add what ingest has not maintained to the report aggregates, commit summaries and Rule Set
    /// versions seen and exit
    Backfill,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    tracing_subscriber::fmt()
        .json()
        .flatten_event(true)
        .with_current_span(true)
        .with_span_list(false)
        .with_env_filter(config::log_filter()?)
        .with_writer(std::io::stderr)
        .init();
    match cli.command {
        Some(Command::Migrate) => migrate().await,
        Some(Command::Backfill) => backfill().await,
        None => serve().await,
    }
}

async fn migrate() -> Result<()> {
    let pool = database::connect(&config::database_url()?).await?;
    let applied = database::migrate_with_report(&pool).await?;
    if applied.is_empty() {
        tracing::info!("the schema is already up to date");
    }
    for migration in applied {
        tracing::info!(
            version = migration.version,
            name = %migration.description,
            "applied migration"
        );
    }
    tracing::info!("the migrations are applied");
    Ok(())
}

async fn backfill() -> Result<()> {
    let pool = database::connect(&config::database_url()?).await?;
    let repositories = backfill::backfill(&pool)
        .await
        .context("cannot backfill the report aggregates")?;
    tracing::info!(repositories, "the backfill is complete");
    Ok(())
}

async fn serve() -> Result<()> {
    let pool = database::connect_lazily(&config::database_url()?)?;
    let address = config::listen_address()?;
    let overview = config::OverviewConfig::from_env()?;
    let viewer = config::ViewerConfig::from_env()?;
    let policy = config::PolicyLimits::from_env()?;
    let listener = TcpListener::bind(address)
        .await
        .with_context(|| format!("cannot listen on {address}"))?;
    tracing::info!(%address, "the ledger is listening");
    http::run_with_policy_limits(listener, pool, overview, viewer, policy)
        .await
        .context("the server failed")
}
