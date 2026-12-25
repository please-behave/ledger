use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use ledger::{backfill, config, database, healthcheck, http, migration_checks, repository_days};
use std::process::ExitCode;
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
    Migrate {
        /// Only list the pending migrations and change nothing. Exits with 0 when none are
        /// pending, 10 when they are compatible with running instances of the previous release
        /// or the database is empty, 11 when one of them is contracting and 1 when the check failed
        #[arg(long)]
        check: bool,
    },
    /// Exit with 0 when the instance listening in this container is ready, with 1 otherwise
    Healthcheck,
}

#[tokio::main]
async fn main() -> Result<ExitCode> {
    match Cli::parse().command {
        Some(Command::Healthcheck) => Ok(check_health()),
        Some(Command::Migrate { check: true }) => {
            start_logging()?;
            check_migrations().await
        }
        Some(Command::Migrate { check: false }) => Ok(run_logged(migrate()).await),
        None => Ok(run_logged(serve()).await),
    }
}

async fn run_logged(work: impl Future<Output = Result<()>>) -> ExitCode {
    let outcome = match start_logging() {
        Ok(()) => work.await,
        Err(error) => Err(error),
    };
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(error = %format_args!("{error:#}"), "the ledger failed");
            ExitCode::FAILURE
        }
    }
}

/// Logs with the default filter when the configured one is invalid, so that the failure is logged.
fn start_logging() -> Result<()> {
    let (filter, configured) = match config::log_filter() {
        Ok(filter) => (filter, Ok(())),
        Err(error) => (config::default_log_filter(), Err(error)),
    };
    tracing_subscriber::fmt()
        .json()
        .flatten_event(true)
        .with_current_span(true)
        .with_span_list(false)
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
    configured
}

fn check_health() -> ExitCode {
    match config::listen_address().and_then(healthcheck::check) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("not ready: {error:#}");
            ExitCode::FAILURE
        }
    }
}

async fn check_migrations() -> Result<ExitCode> {
    let pool = database::connect(&config::database_url()?).await?;
    let preview = migration_checks::preview(&pool).await?;
    for migration in &preview.pending {
        tracing::info!(
            version = migration.version,
            name = migration.name,
            contracting = migration.oldest_running_release.is_some(),
            oldest_running_release = migration.oldest_running_release,
            "pending migration"
        );
    }
    tracing::info!(
        pending = preview.pending.len(),
        contracting = preview.contracting(),
        "checked the migrations"
    );
    Ok(ExitCode::from(preview.exit_code()))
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

async fn serve() -> Result<()> {
    let database_url = config::database_url()?;
    let time_zone = config::TimeZone::from_env()?;
    let pool = database::connect_lazily_in(&database_url, &time_zone)?;
    let address = config::listen_address()?;
    let overview = config::OverviewConfig::from_env()?;
    let viewer = config::ViewerConfig::from_env()?;
    let policy = config::PolicyLimits::from_env()?;
    let listener = TcpListener::bind(address)
        .await
        .with_context(|| format!("cannot listen on {address}"))?;
    tracing::info!(%address, "the ledger is listening");
    tokio::spawn(backfill::run_in_background(pool.clone(), overview.clone()));
    tokio::spawn(repository_days::close_in_background(pool.clone()));
    let server = async {
        http::run_with_policy_limits(listener, pool, overview, viewer, policy)
            .await
            .context("the server failed")
    };
    let unknown_time_zone = async {
        database::verify_time_zone(&database_url, &time_zone).await?;
        std::future::pending().await
    };
    tokio::select! {
        result = server => result,
        result = unknown_time_zone => result,
    }
}
