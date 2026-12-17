use crate::{commit_summaries, rule_results};
use sqlx::PgPool;

/// The repositories one backfill batch covers.
const BACKFILL_REPOSITORIES: i64 = 100;

/// Adds what ingest has not maintained to the report aggregates, the commit summaries and the Rule
/// Set versions seen, a batch of repositories at a time, and returns the number of repositories it
/// covered.
pub async fn backfill(pool: &PgPool) -> Result<usize, sqlx::Error> {
    let mut after = String::new();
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
        .fetch_all(pool)
        .await?;
        let Some(last) = repositories.last().cloned() else {
            return Ok(covered);
        };
        rule_results::backfill(pool, &repositories).await?;
        commit_summaries::backfill(pool, &repositories).await?;
        covered += repositories.len();
        tracing::info!(repositories = covered, "backfilled a batch of repositories");
        after = last;
    }
}
