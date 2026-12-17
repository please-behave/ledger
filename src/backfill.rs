use crate::{commit_summaries, database, rule_results};
use sqlx::{Connection, PgConnection, PgPool};
use std::time::Duration;

/// The repositories one backfill batch covers.
const BACKFILL_REPOSITORIES: i64 = 100;

/// How long the background run waits before it checks again for a schema that is not ready, a
/// backfill that another instance runs, or one that failed.
const RETRY_AFTER: Duration = Duration::from_secs(30);

/// A backfill that adds what ingest has not maintained to data that ingest keeps. Its batches add
/// nothing twice, so that a batch repeated after a restart or after a run by hand counts once.
#[derive(Clone, Copy)]
enum Backfill {
    RuleResultAggregates,
    CommitSummaries,
}

/// Every backfill, in the order in which the ledger runs them.
const BACKFILLS: [Backfill; 2] = [Backfill::RuleResultAggregates, Backfill::CommitSummaries];

impl Backfill {
    fn name(self) -> &'static str {
        match self {
            Self::RuleResultAggregates => "rule-result-aggregates",
            Self::CommitSummaries => "commit-summaries",
        }
    }

    async fn add(
        self,
        connection: &mut PgConnection,
        repositories: &[String],
    ) -> Result<(), sqlx::Error> {
        match self {
            Self::RuleResultAggregates => rule_results::backfill(connection, repositories).await,
            Self::CommitSummaries => commit_summaries::backfill(connection, repositories).await,
        }
    }
}

/// Runs every incomplete backfill once the schema is ready, retrying until all are complete.
/// The server spawns it after start, so that it delays neither readiness nor ingest.
pub async fn run_in_background(pool: PgPool) {
    loop {
        if database::schema_ready(&pool).await {
            match run_pending(&pool).await {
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
pub async fn run_pending(pool: &PgPool) -> Result<bool, sqlx::Error> {
    let mut complete = true;
    for backfill in BACKFILLS {
        complete &= run(pool, backfill).await?;
    }
    Ok(complete)
}

/// Runs one backfill under its advisory lock, a batch of repositories per transaction that also
/// records where to resume, and records it as complete. Returns false when another runner holds it.
async fn run(pool: &PgPool, backfill: Backfill) -> Result<bool, sqlx::Error> {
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
    let recorded: Option<(String, bool)> = sqlx::query_as(
        "select resume_after, completed_at is not null from backfills where name = $1",
    )
    .bind(name)
    .fetch_optional(&mut *connection)
    .await?;
    let mut after = match recorded {
        Some((_, true)) => return Ok(true),
        Some((resume_after, false)) => resume_after,
        None => String::new(),
    };
    tracing::info!(backfill = name, resume_after = %after, "the backfill starts");
    let mut covered = 0;
    loop {
        let repositories: Vec<String> = sqlx::query_scalar(
            "select repository from attestations where repository > $1
             union
             select repository from pushes where repository > $1
             order by 1 limit $2",
        )
        .bind(&after)
        .bind(BACKFILL_REPOSITORIES)
        .fetch_all(&mut *connection)
        .await?;
        let Some(last) = repositories.last().cloned() else {
            sqlx::query(
                "insert into backfills (name, resume_after, completed_at) values ($1, $2, now())
                 on conflict (name) do update set completed_at = excluded.completed_at",
            )
            .bind(name)
            .bind(&after)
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
        backfill.add(&mut transaction, &repositories).await?;
        sqlx::query(
            "insert into backfills (name, resume_after) values ($1, $2)
             on conflict (name) do update set resume_after = excluded.resume_after",
        )
        .bind(name)
        .bind(&last)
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
