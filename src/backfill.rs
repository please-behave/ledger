use crate::config::OverviewConfig;
use crate::{commit_summaries, database, policy_requirements, repository_days, rule_results};
use sqlx::{Connection, PgConnection, PgPool};
use std::time::Duration;

/// The repositories one backfill batch covers.
const BACKFILL_REPOSITORIES: i64 = 100;

/// How long the background run waits before it checks again for a schema that is not ready, a
/// backfill that another instance runs, or one that failed.
const RETRY_AFTER: Duration = Duration::from_secs(30);

/// A backfill that adds what ingest has not maintained to data that ingest keeps, or recomputes
/// what ingest keeps after its computation changed. Its batches add nothing twice, so that a batch
/// repeated after a restart or after a run by hand counts once.
#[derive(Clone, Copy)]
enum Backfill {
    RuleResultAggregates,
    CommitSummaries,
    RuleSetCompleteness,
    RepositoryDays,
    PolicySummaryDates,
    TimeZoneDates,
    PolicyRepositories,
}

/// Every backfill, in the order in which the ledger runs them.
const BACKFILLS: [Backfill; 7] = [
    Backfill::RuleResultAggregates,
    Backfill::CommitSummaries,
    Backfill::RuleSetCompleteness,
    Backfill::RepositoryDays,
    Backfill::PolicySummaryDates,
    Backfill::TimeZoneDates,
    Backfill::PolicyRepositories,
];

/// The repositories after `after` with an attestation or a push record, in order.
const REPOSITORIES_WITH_FACTS: &str = "
    select repository_id from attestations where repository_id > $1
    union
    select repository_id from pushes where repository_id > $1
    order by 1 limit $2";

/// The repositories after `after` with a kept policy summary, in order.
const REPOSITORIES_WITH_SUMMARIES: &str = "
    select distinct repository_id from repository_policy_summaries where repository_id > $1
    order by 1 limit $2";

/// The repositories after `after` of the owners that ever bound a policy, in order.
const REPOSITORIES_OF_BINDING_OWNERS: &str = "
    select repository_id from repository_inventory
    where repository_id > $1
      and (platform, host, owner) in (select platform, host, owner from policy_binding_events)
    order by 1 limit $2";

impl Backfill {
    fn name(self) -> &'static str {
        match self {
            Self::RuleResultAggregates => "rule-result-aggregates",
            Self::CommitSummaries => "commit-summaries",
            Self::RuleSetCompleteness => "enabled-rule-set-completeness",
            Self::RepositoryDays => "repository-days",
            Self::PolicySummaryDates => "policy-summary-dates",
            Self::TimeZoneDates => "time-zone-dates",
            Self::PolicyRepositories => "policy-repositories",
        }
    }

    /// The statement that selects the next batch of the repositories the backfill covers.
    fn repositories(self) -> &'static str {
        match self {
            Self::RepositoryDays => repository_days::REPOSITORIES_WITH_HISTORY,
            Self::PolicySummaryDates | Self::TimeZoneDates => REPOSITORIES_WITH_SUMMARIES,
            Self::PolicyRepositories => REPOSITORIES_OF_BINDING_OWNERS,
            _ => REPOSITORIES_WITH_FACTS,
        }
    }

    /// Whether the backfill can start: the end-of-day state waits for the first close, which
    /// fixes the last day it covers.
    async fn ready(self, connection: &mut PgConnection) -> Result<bool, sqlx::Error> {
        match self {
            Self::RepositoryDays => Ok(repository_days::last_closed(connection).await?.is_some()),
            _ => Ok(true),
        }
    }

    /// The name under which the database records the backfill, or none when it has nothing to do.
    /// The kept policy state dates stages and waivers by the start of a day, so a changed time zone
    /// recomputes it: its record names the zone, replaces that of the zone before, and is missing
    /// while the zone has always been UTC.
    async fn record(self, connection: &mut PgConnection) -> Result<Option<String>, sqlx::Error> {
        if !matches!(self, Self::TimeZoneDates) {
            return Ok(Some(self.name().to_owned()));
        }
        let name: Option<String> = sqlx::query_scalar(
            "select $1 || '/' || current_setting('TimeZone')
             where current_setting('TimeZone') <> 'UTC'
                or exists (select 1 from backfills where name like $1 || '/%')",
        )
        .bind(self.name())
        .fetch_optional(&mut *connection)
        .await?;
        if let Some(name) = &name {
            sqlx::query(
                "with replaced as (
                     delete from backfills where name like $1 || '/%' and name <> $2
                 )
                 insert into backfills (name) values ($2) on conflict (name) do nothing",
            )
            .bind(self.name())
            .bind(name)
            .execute(connection)
            .await?;
        }
        Ok(name)
    }

    async fn add(
        self,
        connection: &mut PgConnection,
        repositories: &[i64],
        config: &OverviewConfig,
    ) -> Result<(), sqlx::Error> {
        match self {
            Self::RuleResultAggregates => rule_results::backfill(connection, repositories).await,
            Self::CommitSummaries => commit_summaries::backfill(connection, repositories).await,
            Self::RuleSetCompleteness => {
                database::recompute_rule_set_completeness(connection, repositories).await?;
                policy_requirements::keep(
                    connection,
                    &policy_requirements::Selection::Repositories(repositories),
                    config,
                )
                .await
            }
            Self::RepositoryDays => repository_days::backfill(connection, repositories).await,
            Self::PolicySummaryDates | Self::TimeZoneDates | Self::PolicyRepositories => {
                policy_requirements::keep(
                    connection,
                    &policy_requirements::Selection::Repositories(repositories),
                    config,
                )
                .await
            }
        }
    }
}

/// Runs every incomplete backfill once the schema is ready, retrying until all are complete.
/// The server spawns it after start, so that it delays neither readiness nor ingest.
pub async fn run_in_background(pool: PgPool, config: OverviewConfig) {
    loop {
        if database::schema_ready(&pool).await {
            match run_pending(&pool, &config).await {
                Ok(true) => return,
                Ok(false) => {}
                Err(error) => tracing::warn!(%error, "a backfill failed and will be retried"),
            }
        }
        tokio::time::sleep(RETRY_AFTER).await;
    }
}

/// Runs each backfill that is not recorded as complete and that no other runner holds, and
/// returns whether all are complete.
pub async fn run_pending(pool: &PgPool, config: &OverviewConfig) -> Result<bool, sqlx::Error> {
    let mut complete = true;
    for backfill in BACKFILLS {
        complete &= run(pool, backfill, config).await?;
    }
    Ok(complete)
}

/// Runs one backfill under its advisory lock, a batch of repositories per transaction that also
/// records where to resume, and records it as complete. Returns false when another runner holds it.
async fn run(
    pool: &PgPool,
    backfill: Backfill,
    config: &OverviewConfig,
) -> Result<bool, sqlx::Error> {
    let name = backfill.name();
    let mut connection = pool.acquire().await?;
    // Closing the connection releases the session lock on every way out, also after an error.
    connection.close_on_drop();
    let locked: bool =
        sqlx::query_scalar("select pg_try_advisory_lock(hashtextextended('backfill/' || $1, 0))")
            .bind(name)
            .fetch_one(&mut *connection)
            .await?;
    if !locked {
        return Ok(false);
    }
    let Some(record) = backfill.record(&mut connection).await? else {
        return Ok(true);
    };
    let recorded: Option<(i64, bool)> = sqlx::query_as(
        "select resume_after, completed_at is not null from backfills where name = $1",
    )
    .bind(&record)
    .fetch_optional(&mut *connection)
    .await?;
    let mut after = match recorded {
        Some((_, true)) => return Ok(true),
        Some((resume_after, false)) => resume_after,
        None => 0,
    };
    if !backfill.ready(&mut connection).await? {
        return Ok(false);
    }
    tracing::info!(backfill = name, resume_after = after, "the backfill starts");
    let mut covered = 0;
    loop {
        let repositories: Vec<i64> = sqlx::query_scalar(backfill.repositories())
            .bind(after)
            .bind(BACKFILL_REPOSITORIES)
            .fetch_all(&mut *connection)
            .await?;
        let Some(last) = repositories.last().copied() else {
            sqlx::query(
                "insert into backfills (name, resume_after, completed_at) values ($1, $2, now())
                 on conflict (name) do update set completed_at = excluded.completed_at",
            )
            .bind(&record)
            .bind(after)
            .execute(&mut *connection)
            .await?;
            tracing::info!(
                backfill = name,
                repositories = covered,
                "the backfill is complete"
            );
            return Ok(true);
        };
        let mut transaction = connection.begin().await?;
        backfill
            .add(&mut transaction, &repositories, config)
            .await?;
        sqlx::query(
            "insert into backfills (name, resume_after) values ($1, $2)
             on conflict (name) do update set resume_after = excluded.resume_after",
        )
        .bind(&record)
        .bind(last)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        covered += repositories.len();
        tracing::info!(
            backfill = name,
            repositories = covered,
            "backfilled a batch of repositories"
        );
        after = last;
    }
}
