use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use ledger::{config, database, http, platform_facts, policy_normalization, policy_requirements};
use tokio::net::TcpListener;

#[derive(Parser)]
#[command(version, about = "The Please Behave ledger")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Apply the embedded database migrations, normalize stored policy registrations, backfill the current state and exit
    Migrate,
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
    let normalized = policy_normalization::backfill(&pool).await?;
    if normalized > 0 {
        tracing::info!(normalized, "the stored policy registrations are normalized");
    }
    let repositories = database::backfill_current_attestations(&pool).await?;
    if repositories > 0 {
        tracing::info!(repositories, "the current attestations are backfilled");
    }
    let repositories = database::backfill_current_releases(&pool).await?;
    if repositories > 0 {
        tracing::info!(repositories, "the current releases are backfilled");
    }
    let repositories = database::backfill_current_deployments(&pool).await?;
    if repositories > 0 {
        tracing::info!(repositories, "the current deployments are backfilled");
    }
    let heads = platform_facts::backfill_current_heads(&pool).await?;
    if heads > 0 {
        tracing::info!(heads, "the current heads are backfilled");
    }
    let repositories = platform_facts::backfill_current_evidenced_heads(&pool).await?;
    if repositories > 0 {
        tracing::info!(repositories, "the current evidenced heads are backfilled");
    }
    let repositories = platform_facts::backfill_current_observation_gaps(&pool).await?;
    if repositories > 0 {
        tracing::info!(repositories, "the observation gaps are backfilled");
    }
    let repositories = database::backfill_current_rule_set_completeness(&pool).await?;
    if repositories > 0 {
        tracing::info!(repositories, "the rule set completeness is backfilled");
    }
    let repositories = policy_requirements::backfill_policy_requirements(&pool).await?;
    if repositories > 0 {
        tracing::info!(repositories, "the policy requirements are backfilled");
    }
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
