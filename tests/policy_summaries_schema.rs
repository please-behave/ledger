mod support {
    pub mod postgres;
}

use serde_json::{Value, json};
use sqlx::migrate::Migrator;
use sqlx::types::{Json, chrono::NaiveDate};
use support::postgres::postgres;

const MIGRATIONS: Migrator = sqlx::migrate!();
/// The last schema that keys state by the name of a repository, which the statements here use.
const KEYED_BY_NAME: i64 = 20_270_102_000_001;
const PREVIOUS_RELEASE: i64 = 20_261_214_000_008;
const SUMMARY: &str = "
    insert into repository_policy_summaries (repository, applies_from, outcome, reasons)
    values ('github.com/owner/name', '2026-12-14', 'missing',
            '[{\"set\": {\"source\": \"github.com/sets\", \"path\": \"sets\", \"id\": \"base\"}, \"outcome\": \"missing\"}]')";

const UNKNOWN_OUTCOME: &str = "
    insert into repository_policy_summaries (repository, applies_from, outcome, reasons)
    values ('github.com/owner/name', '2026-12-15', 'unknown', '[]')";

// @verifies REQ-0002: migrate applies the policy summaries expansion on the schema of the previous release.
#[tokio::test]
async fn the_policy_summaries_expansion_applies_to_the_previous_release_and_accepts_plain_sql() {
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(PREVIOUS_RELEASE, &pool)
        .await
        .expect("apply the previous release");

    MIGRATIONS
        .run_to(KEYED_BY_NAME, &pool)
        .await
        .expect("expand");
    sqlx::raw_sql(SUMMARY)
        .execute(&pool)
        .await
        .expect("write the summary");

    let rows: Vec<(String, NaiveDate, String, Json<Value>)> = sqlx::query_as(
        "select repository, applies_from, outcome, reasons from repository_policy_summaries",
    )
    .fetch_all(&pool)
    .await
    .expect("read the summary");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].2, "missing");
    assert_eq!(rows[0].3.0[0]["set"]["id"], json!("base"));
}

#[tokio::test]
async fn a_summary_has_one_row_per_repository_and_date_and_a_known_outcome() {
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(KEYED_BY_NAME, &pool)
        .await
        .expect("migrate");

    sqlx::raw_sql(SUMMARY).execute(&pool).await.expect("first");
    let again = sqlx::raw_sql(SUMMARY).execute(&pool).await;
    let unknown = sqlx::raw_sql(UNKNOWN_OUTCOME).execute(&pool).await;

    assert!(again.is_err(), "a date holds one row");
    assert!(unknown.is_err(), "the outcome is one of the five");
}
