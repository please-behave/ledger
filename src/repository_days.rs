use chrono::{DateTime, Duration as Elapsed, NaiveDate, Utc};
use sqlx::{Connection, FromRow, PgConnection, PgExecutor, PgPool};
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
/// history, to `last`, which have ended, keeping rows written before. What held after `since`, when
/// the last closed day ended, and before `first` counts as seen on `first`.
pub(crate) async fn write(
    connection: &mut PgConnection,
    repositories: &[String],
    first: Option<NaiveDate>,
    last: NaiveDate,
    since: Option<DateTime<Utc>>,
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
    .bind(since)
    .execute(connection)
    .await?;
    Ok(())
}

/// The last closed day.
#[derive(FromRow)]
pub(crate) struct Closed {
    pub last_day: NaiveDate,
    /// When it ended in the time zone it was closed in, which its rows describe.
    pub ended_at: DateTime<Utc>,
    /// The last day whose rows count: the last closed day, unless it has not ended yet in the
    /// present time zone, which lies further west than the one it was closed in.
    pub last_ended: NaiveDate,
}

/// A record `repository-days/<zone>` of `backfills` names the time zone the last closed day was
/// closed in, and none means UTC.
const CLOSED: &str = "
    select last_day, last_day_end at time zone zone + interval '1 microsecond' as ended_at,
           least(last_day, current_date - 1) as last_ended
    from (
        select last_day, last_day + 1 - interval '1 microsecond' as last_day_end,
               coalesce((select substr(name, length('repository-days/') + 1)
                         from backfills where name like 'repository-days/%'), 'UTC') as zone
        from repository_days_closed
    ) as closed";

/// The last closed day, if a close has run.
pub(crate) async fn last_closed(
    executor: impl PgExecutor<'_>,
) -> Result<Option<Closed>, sqlx::Error> {
    sqlx::query_as(CLOSED).fetch_optional(executor).await
}

/// Records the last closed day with the time zone of the connection.
async fn record_closed(connection: &mut PgConnection, last: NaiveDate) -> Result<(), sqlx::Error> {
    let mut transaction = connection.begin().await?;
    sqlx::query(
        "insert into repository_days_closed (last_day) values ($1)
         on conflict (only_row) do update set last_day = excluded.last_day",
    )
    .bind(last)
    .execute(&mut *transaction)
    .await?;
    sqlx::query(
        "delete from backfills
         where name like 'repository-days/%'
           and name <> 'repository-days/' || current_setting('TimeZone')",
    )
    .execute(&mut *transaction)
    .await?;
    sqlx::query(
        "insert into backfills (name, completed_at)
         select 'repository-days/' || current_setting('TimeZone'), now()
         where current_setting('TimeZone') <> 'UTC'
         on conflict (name) do nothing",
    )
    .execute(&mut *transaction)
    .await?;
    transaction.commit().await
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
    let last: NaiveDate = sqlx::query_scalar("select $1::timestamptz::date - 1")
        .bind(now - CLOSE_AFTER)
        .fetch_one(&mut *connection)
        .await?;
    let (first, since) = match last_closed(&mut *connection).await? {
        Some(closed) if closed.last_day >= last => return Ok(true),
        Some(closed) => (
            closed.last_day.succ_opt().unwrap_or(last),
            Some(closed.ended_at),
        ),
        None => (last, None),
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
        write(&mut transaction, &repositories, Some(first), last, since).await?;
        transaction.commit().await?;
        after = next;
    }
    record_closed(&mut connection, last).await?;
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
    if let Some(closed) = last_closed(&mut *connection).await? {
        write(connection, repositories, None, closed.last_ended, None).await?;
    }
    Ok(())
}
