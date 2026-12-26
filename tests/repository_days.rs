mod support {
    pub mod migrated;
    pub mod postgres;
}

use chrono::{DateTime, NaiveDate, Utc};
use ledger::config::OverviewConfig;
use ledger::{backfill, repository_days};
use sqlx::PgPool;
use support::migrated::{migrated_pool, migrated_postgres};

const CHANGING: &str = "github.com/owner/changing";
const LATE: &str = "github.com/owner/late";
const STEADY: &str = "github.com/owner/steady";

type Row = (
    String,
    NaiveDate,
    Option<i16>,
    Option<i16>,
    Option<i16>,
    Vec<i16>,
    i16,
);

/// A history with changes within a day, a forecast that has come and one that has not,
/// `not_required`, `waived` and monitoring changes, and a repository whose history starts later.
const HISTORY: &str = "
    insert into repository_state_intervals
        (repository_id, dimension, rule_set_source, rule_set_path, rule_set_id, outcome, valid_from,
         forecast)
    values
        (identify_repository('github.com/owner/changing'), 'status', null, null, null, 'current:PASS',
         '2026-11-01 10:00Z', false),
        (identify_repository('github.com/owner/changing'), 'status', null, null, null, 'current:FAIL',
         '2026-11-02 09:00Z', false),
        (identify_repository('github.com/owner/changing'), 'status', null, null, null, 'current:PASS',
         '2026-11-02 11:00Z', false),
        (identify_repository('github.com/owner/changing'), 'status', null, null, null, 'overdue:PASS',
         '2026-11-03 12:00Z', true),
        (identify_repository('github.com/owner/changing'), 'status', null, null, null, 'unknown',
         '2099-01-01 00:00Z', true),
        (identify_repository('github.com/owner/changing'), 'rule_set', 'src', 'x', 'x', 'met', '2026-11-01 10:00Z', false),
        (identify_repository('github.com/owner/changing'), 'rule_set', 'src', 'x', 'x', 'failing',
         '2026-11-02 08:00Z', false),
        (identify_repository('github.com/owner/changing'), 'rule_set', 'src', 'x', 'x', 'met', '2026-11-02 20:00Z', false),
        (identify_repository('github.com/owner/changing'), 'rule_set', 'src', 'x', 'x', 'not_required',
         '2026-11-03 00:30Z', false),
        (identify_repository('github.com/owner/changing'), 'rule_set', 'src', 'y', 'y', 'waived',
         '2026-11-01 10:00Z', false),
        (identify_repository('github.com/owner/late'), 'status', null, null, null, 'never_integrated',
         '2026-11-03 06:00Z', false),
        (identify_repository('github.com/owner/steady'), 'status', null, null, null, 'pending:ERROR',
         '2026-11-01 00:00Z', false),
        (identify_repository('github.com/owner/steady'), 'rule_set', 'src', 'x', 'x', 'outdated',
         '2026-11-01 00:00Z', false);
    insert into repository_monitoring_events
        (repository_id, repository, event, mode, note, actor_id, actor_name, occurred_at)
    values
        (identify_repository('github.com/owner/changing'), 'github.com/owner/changing', 'set', 'lenient', 'migration', '1', 'admin',
         '2026-11-02 12:00Z'),
        (identify_repository('github.com/owner/changing'), 'github.com/owner/changing', 'clear', null, null, '1', 'admin', '2026-11-03 13:00Z'),
        (identify_repository('github.com/owner/steady'), 'github.com/owner/steady', 'set', 'ignored', 'archived', '1', 'admin',
         '2026-11-01 00:00Z');
";

fn at(instant: &str) -> DateTime<Utc> {
    instant.parse().expect("an instant")
}

fn day(day: &str) -> NaiveDate {
    day.parse().expect("a day")
}

async fn with_history() -> (support::migrated::TestDatabase, PgPool) {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    sqlx::raw_sql(HISTORY)
        .execute(&pool)
        .await
        .expect("store the history");
    (postgres, pool)
}

async fn rows(pool: &PgPool) -> Vec<Row> {
    sqlx::query_as(
        "select (select name from repositories where id = repository_id) as repository, day, state, verdict, monitoring,
                array[met, failing, outdated, missing, no_evidence, waived], seen
         from repository_days order by repository, day",
    )
    .fetch_all(pool)
    .await
    .expect("read the rows")
}

async fn last_closed(pool: &PgPool) -> Option<NaiveDate> {
    sqlx::query_scalar("select last_day from repository_days_closed")
        .fetch_optional(pool)
        .await
        .expect("read the last closed day")
}

async fn close(pool: &PgPool, now: &str) {
    assert!(
        repository_days::close_at(pool, at(now))
            .await
            .expect("close")
    );
}

fn row(
    repository: &str,
    on: &str,
    codes: (Option<i16>, Option<i16>, Option<i16>),
    counts: [i16; 6],
    seen: i16,
) -> Row {
    (
        repository.to_owned(),
        day(on),
        codes.0,
        codes.1,
        codes.2,
        counts.to_vec(),
        seen,
    )
}

/// The rows the history defines: state current 2, pending 3, overdue 4, never integrated 0;
/// verdict pass 0, error 2; monitoring lenient 0, ignored 1; counts met, failing, outdated,
/// missing, no evidence, waived; seen failing 1, waived 2, lenient 4, ignored 8.
fn expected() -> Vec<Row> {
    vec![
        row(
            CHANGING,
            "2026-11-01",
            (Some(2), Some(0), None),
            [1, 0, 0, 0, 0, 1],
            2,
        ),
        row(
            CHANGING,
            "2026-11-02",
            (Some(2), Some(0), Some(0)),
            [1, 0, 0, 0, 0, 1],
            7,
        ),
        row(
            CHANGING,
            "2026-11-03",
            (Some(4), Some(0), None),
            [0, 0, 0, 0, 0, 1],
            6,
        ),
        row(LATE, "2026-11-03", (Some(0), None, None), [0; 6], 0),
        row(
            STEADY,
            "2026-11-01",
            (Some(3), Some(2), Some(1)),
            [0, 0, 1, 0, 0, 0],
            8,
        ),
        row(
            STEADY,
            "2026-11-02",
            (Some(3), Some(2), Some(1)),
            [0, 0, 1, 0, 0, 0],
            8,
        ),
        row(
            STEADY,
            "2026-11-03",
            (Some(3), Some(2), Some(1)),
            [0, 0, 1, 0, 0, 0],
            8,
        ),
    ]
}

// @verifies REQ-0143: the first close and the backfill keep for every repository and closed day
// of its history the end-of-day state the intervals define, with what held within the day in
// `seen`, a forecast only once it has come and `not_required` counted nowhere.
#[tokio::test]
async fn the_close_and_the_backfill_keep_the_end_of_day_state_of_the_intervals() {
    let (_postgres, pool) = with_history().await;

    close(&pool, "2026-11-04T00:20:00Z").await;
    let closed = rows(&pool).await;
    let complete = backfill::run_pending(&pool, &OverviewConfig::default())
        .await
        .expect("backfill");

    let newest: Vec<Row> = expected()
        .into_iter()
        .filter(|row| row.1 == day("2026-11-03"))
        .collect();
    assert_eq!(closed, newest, "the first close keeps only the newest day");
    assert!(complete);
    assert_eq!(rows(&pool).await, expected());
}

// @verifies REQ-0143: a day is closed only 15 minutes after it ends.
#[tokio::test]
async fn a_day_is_closed_only_fifteen_minutes_after_it_ends() {
    let (_postgres, pool) = with_history().await;

    close(&pool, "2026-11-04T00:14:59Z").await;
    assert_eq!(last_closed(&pool).await, Some(day("2026-11-02")));
    close(&pool, "2026-11-04T00:15:00Z").await;

    assert_eq!(last_closed(&pool).await, Some(day("2026-11-03")));
    assert_eq!(
        rows(&pool).await,
        expected()
            .into_iter()
            .filter(|row| row.1 >= day("2026-11-02"))
            .collect::<Vec<_>>()
    );
}

// @verifies REQ-0143: a close keeps a row written earlier, closes every day since the last closed
// day, and a second close of the same day writes nothing.
#[tokio::test]
async fn a_close_keeps_rows_and_closes_a_day_once() {
    let (_postgres, pool) = with_history().await;
    close(&pool, "2026-11-02T00:20:00Z").await;
    sqlx::query(
        "insert into repository_days
             (repository_id, day, met, failing, outdated, missing, no_evidence, waived, seen)
         values (identify_repository($1), date '2026-11-02', 9, 9, 9, 9, 9, 9, 0)",
    )
    .bind(CHANGING)
    .execute(&pool)
    .await
    .expect("write a row earlier");

    close(&pool, "2026-11-04T01:00:00Z").await;
    sqlx::query("delete from repository_days where day = date '2026-11-03'")
        .execute(&pool)
        .await
        .expect("forget the newest day");
    close(&pool, "2026-11-04T23:00:00Z").await;

    let mut kept = expected();
    kept.retain(|row| row.1 == day("2026-11-01") || row.1 == day("2026-11-02"));
    kept[1] = row(CHANGING, "2026-11-02", (None, None, None), [9; 6], 0);
    assert_eq!(rows(&pool).await, kept);
    assert_eq!(last_closed(&pool).await, Some(day("2026-11-03")));
}

// @verifies REQ-0126, REQ-0169: the backfill of the end-of-day state waits for the first close and resumes
// after its last recorded batch.
#[tokio::test]
async fn the_day_backfill_waits_for_the_first_close_and_resumes_after_its_last_batch() {
    let (_postgres, pool) = with_history().await;

    let before_close = backfill::run_pending(&pool, &OverviewConfig::default())
        .await
        .expect("backfill before the first close");
    close(&pool, "2026-11-04T00:20:00Z").await;
    // As if the ledger stopped after the batch that ended with the first repository.
    sqlx::query(
        "insert into backfills (name, resume_after) values ('repository-days', identify_repository($1))
         on conflict (name) do update set resume_after = excluded.resume_after",
    )
    .bind(CHANGING)
    .execute(&pool)
    .await
    .expect("record an interrupted backfill");
    let resumed = backfill::run_pending(&pool, &OverviewConfig::default())
        .await
        .expect("resume");

    assert!(!before_close);
    assert!(resumed);
    let mut written = expected();
    written.retain(|row| row.0 != CHANGING || row.1 == day("2026-11-03"));
    assert_eq!(rows(&pool).await, written);
}
