mod support {
    pub mod postgres;
}

use sqlx::migrate::Migrator;
use sqlx::types::chrono::{DateTime, Utc};
use support::postgres::postgres;

const MIGRATIONS: Migrator = sqlx::migrate!();
/// The last schema that keys state by the name of a repository, which the statements here use.
const KEYED_BY_NAME: i64 = 20_270_102_000_001;
const PREVIOUS_RELEASE: i64 = 20_261_214_000_006;
const GAP: &str = "
    insert into repository_current_observation_gaps
        (platform, host, owner, name, first_uncovered_at, observed_heads_since_evidence)
    values ('github', 'github.com', 'owner', 'name', '2026-12-14T10:00:00Z', 3)";
const COVERED: &str = "
    insert into repository_current_observation_gaps
        (platform, host, owner, name, first_uncovered_at, observed_heads_since_evidence)
    values ('github', 'github.com', 'owner', 'covered', null, 0)";
const GAP_WITHOUT_TIME: &str = "
    insert into repository_current_observation_gaps
        (platform, host, owner, name, first_uncovered_at, observed_heads_since_evidence)
    values ('github', 'github.com', 'owner', 'broken', null, 2)";

// @verifies REQ-0002: migrate applies the observation gap expansion on the schema of the previous release.
#[tokio::test]
async fn the_observation_gap_expansion_applies_to_the_previous_release_and_accepts_plain_sql() {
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
    sqlx::raw_sql(GAP)
        .execute(&pool)
        .await
        .expect("write the gap");
    sqlx::raw_sql(COVERED)
        .execute(&pool)
        .await
        .expect("write a covered repository");

    let gaps: Vec<(String, Option<DateTime<Utc>>, i64)> = sqlx::query_as(
        "select repository, first_uncovered_at, observed_heads_since_evidence
         from repository_current_observation_gaps order by repository",
    )
    .fetch_all(&pool)
    .await
    .expect("read the gaps");
    assert_eq!(gaps.len(), 2);
    assert_eq!(gaps[0], ("github.com/owner/covered".into(), None, 0));
    assert_eq!(gaps[1].0, "github.com/owner/name");
    assert_eq!(
        gaps[1].1.expect("first uncovered").to_rfc3339(),
        "2026-12-14T10:00:00+00:00"
    );
    assert_eq!(gaps[1].2, 3);
}

#[tokio::test]
async fn a_repository_has_one_gap_and_a_counted_gap_has_a_time() {
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(KEYED_BY_NAME, &pool)
        .await
        .expect("migrate");
    sqlx::raw_sql(GAP).execute(&pool).await.expect("first");

    let duplicate = sqlx::raw_sql(GAP).execute(&pool).await;
    let without_time = sqlx::raw_sql(GAP_WITHOUT_TIME).execute(&pool).await;

    assert!(
        duplicate.is_err(),
        "a second row for the repository is rejected"
    );
    assert!(
        without_time.is_err(),
        "observations since the evidence need a first one"
    );
}
