use chrono::{DateTime, Duration as Elapsed, NaiveDate, Utc};
use sqlx::{Connection, PgConnection, PgPool};
use std::time::Duration;

/// The repositories one transaction of the close or the backfill covers.
const REPOSITORIES_PER_BATCH: i64 = 100;

/// How long after its end a day is closed, so that the facts written at its end have committed.
const CLOSE_AFTER: Elapsed = Elapsed::minutes(15);

/// How often the background close checks for a day to close.
const CHECK_EVERY: Duration = Duration::from_secs(300);

/// The repositories after `after` that have a state interval or a monitoring event, in order.
pub(crate) const REPOSITORIES_WITH_HISTORY: &str = "
    select repository from repository_state_intervals where repository > $1
    union
    select repository from repository_monitoring_events where repository > $1
    order by 1 limit $2";

/// Writes the rows of the repositories for the days from `first`, or from the start of their
/// history, to `last`, which have ended, keeping rows written before.
pub(crate) async fn write(
    connection: &mut PgConnection,
    repositories: &[String],
    first: Option<NaiveDate>,
    last: NaiveDate,
) -> Result<(), sqlx::Error> {
    sqlx::query(concat!(
        "with ",
        include_str!("repository_day_codes.sql"),
        ", ",
        include_str!("repository_days.sql")
    ))
    .bind(repositories)
    .bind(first)
    .bind(last)
    .execute(connection)
    .await?;
    Ok(())
}

/// The last closed day, if a close has run.
pub(crate) async fn last_closed(
    connection: &mut PgConnection,
) -> Result<Option<NaiveDate>, sqlx::Error> {
    sqlx::query_scalar("select last_day from repository_days_closed")
        .fetch_optional(connection)
        .await
}

/// Closes every day that ended at least 15 minutes before `now` and is later than the last closed
/// day, or only the newest such day when no close has run, and records it as the last closed day.
/// Returns false when another instance closes. Days before the first close are the backfill's.
pub async fn close_at(pool: &PgPool, now: DateTime<Utc>) -> Result<bool, sqlx::Error> {
    let mut connection = pool.acquire().await?;
    // Closing the connection releases the session lock on every way out, also after an error.
    connection.close_on_drop();
    let locked: bool = sqlx::query_scalar(
        "select pg_try_advisory_lock(hashtextextended('repository-days/close', 0))",
    )
    .fetch_one(&mut *connection)
    .await?;
    if !locked {
        return Ok(false);
    }
    let Some(last) = (now - CLOSE_AFTER).date_naive().pred_opt() else {
        return Ok(true);
    };
    let first = match last_closed(&mut connection).await? {
        Some(closed) if closed >= last => return Ok(true),
        Some(closed) => closed.succ_opt().unwrap_or(last),
        None => last,
    };
    let mut after = String::new();
    loop {
        let repositories: Vec<String> = sqlx::query_scalar(REPOSITORIES_WITH_HISTORY)
            .bind(&after)
            .bind(REPOSITORIES_PER_BATCH)
            .fetch_all(&mut *connection)
            .await?;
        let Some(next) = repositories.last().cloned() else {
            break;
        };
        let mut transaction = connection.begin().await?;
        write(&mut transaction, &repositories, Some(first), last).await?;
        transaction.commit().await?;
        after = next;
    }
    sqlx::query(
        "insert into repository_days_closed (last_day) values ($1)
         on conflict (only_row) do update set last_day = excluded.last_day",
    )
    .bind(last)
    .execute(&mut *connection)
    .await?;
    tracing::info!(%first, %last, "closed the end-of-day state of the repositories");
    Ok(true)
}

/// Closes the days that have ended, checking again every five minutes and after a failure.
pub async fn close_in_background(pool: PgPool) {
    loop {
        if crate::database::schema_ready(&pool).await
            && let Err(error) = close_at(&pool, Utc::now()).await
        {
            tracing::warn!(%error, "closing the days failed and will be retried");
        }
        tokio::time::sleep(CHECK_EVERY).await;
    }
}

/// Writes the rows of the repositories for every closed day of their history, so that the days
/// before the first close are kept too. Without a close there is nothing to backfill yet.
pub(crate) async fn backfill(
    connection: &mut PgConnection,
    repositories: &[String],
) -> Result<(), sqlx::Error> {
    if let Some(last) = last_closed(connection).await? {
        write(connection, repositories, None, last).await?;
    }
    Ok(())
}
