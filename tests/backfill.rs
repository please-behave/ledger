mod support {
    pub mod http_post;
    pub mod http_response;
    pub mod migrated;
    pub mod postgres;
}

use chrono::Utc;
use ledger::config::OverviewConfig;
use ledger::{backfill, http, repository_days};
use serde_json::json;
use sqlx::PgPool;
use std::net::SocketAddr;
use support::http_post::post;
use support::migrated::{migrated_pool, migrated_postgres};
use tokio::net::TcpListener;

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const FIRST: &str = "github.com/owner/first";
const SECOND: &str = "github.com/owner/second";

type Aggregates = (
    Vec<(String, String, String, i64)>,
    Vec<(String, String, bool)>,
);
type Recorded = Vec<(String, String, bool)>;

async fn start_service(pool: PgPool) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(http::run(listener, pool));
    address
}

async fn ingest(address: SocketAddr, repository: &str) {
    let body = json!({
        "sender": "ci",
        "attestation": {
            "schema_version": 1,
            "repository": repository,
            "commit": COMMIT,
            "execution_points": ["check"],
            "overall": "PASS",
            "results": [{"id": "lint", "kind": "check", "status": "PASS"}]
        }
    })
    .to_string();
    let (status, body) =
        tokio::task::spawn_blocking(move || post(address, "/v1/attestations", &body))
            .await
            .expect("the request finishes");
    assert_eq!(status, 201, "{body}");
}

/// Ingests a check attestation for each repository and forgets what ingest kept, as for facts
/// stored before the release that keeps the aggregates, and returns what ingest kept.
async fn stored_before_the_aggregates(pool: &PgPool) -> Aggregates {
    let address = start_service(pool.clone()).await;
    ingest(address, FIRST).await;
    ingest(address, SECOND).await;
    let ingested = aggregates(pool).await;
    forget(pool, "").await;
    repository_days::close_at(pool, Utc::now())
        .await
        .expect("close the days");
    ingested
}

/// Forgets what ingest and backfill kept for the repositories from `from` on.
async fn forget(pool: &PgPool, from: &str) {
    sqlx::query(
        "with forgotten as (select id from repositories where name >= $1),
              days as (delete from rule_result_days where repository_id in (table forgotten)),
              totals as (delete from rule_result_totals where repository_id in (table forgotten)),
              runs as (delete from commit_summary_runs where repository_id in (table forgotten)),
              seen as (delete from rule_set_versions_seen where repository_id in (table forgotten))
         delete from commit_summaries where repository_id in (table forgotten)",
    )
    .bind(from)
    .execute(pool)
    .await
    .expect("forget the aggregates");
}

async fn aggregates(pool: &PgPool) -> Aggregates {
    let totals = sqlx::query_as(
        "select (select name from repositories where id = repository_id) as repository, rule_local_id, execution_point, runs from rule_result_totals
         order by repository, rule_local_id, execution_point",
    )
    .fetch_all(pool)
    .await
    .expect("read the totals");
    let summaries = sqlx::query_as(
        "select (select name from repositories where id = repository_id) as repository, commit_sha, first_check_at is not null from commit_summaries
         order by repository, commit_sha",
    )
    .fetch_all(pool)
    .await
    .expect("read the summaries");
    (totals, summaries)
}

/// The recorded backfills over the stored facts. The others cover the repositories with a history, a
/// summary or a bound policy instead: `tests/repository_days.rs`, `tests/policy_evaluation.rs` and
/// `tests/policy_repositories.rs` test them.
async fn recorded(pool: &PgPool) -> Recorded {
    sqlx::query_as(
        "select backfills.name, repositories.name, completed_at is not null
         from backfills join repositories on id = resume_after
         where backfills.name not in ('repository-days', 'policy-summary-dates',
                                      'policy-repositories')
         order by backfills.name",
    )
    .fetch_all(pool)
    .await
    .expect("read the recorded backfills")
}

fn complete_after(repository: &str) -> Recorded {
    [
        "commit-summaries",
        "enabled-rule-set-completeness",
        "rule-result-aggregates",
    ]
    .map(|name| (name.to_owned(), repository.to_owned(), true))
    .to_vec()
}

// @verifies REQ-0126, REQ-0167: a backfill fills the aggregates from the stored facts and records its
// completion with the last repository it covered.
#[tokio::test]
async fn a_backfill_fills_the_aggregates_and_records_its_completion() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let ingested = stored_before_the_aggregates(&pool).await;
    assert_eq!(recorded(&pool).await, []);

    let complete = backfill::run_pending(&pool, &OverviewConfig::default())
        .await
        .expect("backfill");

    assert!(complete);
    assert_eq!(aggregates(&pool).await, ingested);
    assert_eq!(recorded(&pool).await, complete_after(SECOND));
}

// @verifies REQ-0126: a backfill recorded as complete does not run again.
#[tokio::test]
async fn a_completed_backfill_does_not_run_again() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    stored_before_the_aggregates(&pool).await;
    backfill::run_pending(&pool, &OverviewConfig::default())
        .await
        .expect("backfill");
    forget(&pool, "").await;

    let complete = backfill::run_pending(&pool, &OverviewConfig::default())
        .await
        .expect("backfill again");

    assert!(complete);
    assert_eq!(aggregates(&pool).await, (vec![], vec![]));
    assert_eq!(recorded(&pool).await, complete_after(SECOND));
}

// @verifies REQ-0126: of two concurrent runners only one runs a backfill, so that each result
// counts once.
#[tokio::test(flavor = "multi_thread")]
async fn concurrent_runners_count_each_result_once() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let ingested = stored_before_the_aggregates(&pool).await;

    // Holding back their writes lets both runners start before either has counted anything.
    let mut held = pool.begin().await.expect("begin");
    sqlx::query("lock table rule_result_days, rule_result_totals in share mode")
        .execute(&mut *held)
        .await
        .expect("hold back the writes to the aggregates");
    let runner = || {
        let pool = pool.clone();
        tokio::spawn(async move { backfill::run_pending(&pool, &OverviewConfig::default()).await })
    };
    let (first, second) = (runner(), runner());
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    held.commit().await.expect("release the writes");
    let (first, second) = tokio::join!(first, second);
    first.expect("the first runner ends").expect("backfill");
    second.expect("the second runner ends").expect("backfill");
    let complete = backfill::run_pending(&pool, &OverviewConfig::default())
        .await
        .expect("backfill again");

    assert!(complete);
    assert_eq!(aggregates(&pool).await, ingested);
    assert_eq!(recorded(&pool).await, complete_after(SECOND));
}

// @verifies REQ-0126, REQ-0167: a restart resumes after the last recorded batch and counts nothing twice.
#[tokio::test]
async fn a_restart_resumes_after_the_last_recorded_batch() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let ingested = stored_before_the_aggregates(&pool).await;
    backfill::run_pending(&pool, &OverviewConfig::default())
        .await
        .expect("backfill");
    // As if the ledger stopped after the batch of the first repository.
    forget(&pool, SECOND).await;
    sqlx::query(
        "update backfills
         set resume_after = (select id from repositories where name = $1), completed_at = null",
    )
    .bind(FIRST)
    .execute(&pool)
    .await
    .expect("record an interrupted backfill");

    let complete = backfill::run_pending(&pool, &OverviewConfig::default())
        .await
        .expect("resume");

    assert!(complete);
    assert_eq!(aggregates(&pool).await, ingested);
    assert_eq!(recorded(&pool).await, complete_after(SECOND));
}

// @verifies REQ-0167: on a database that an earlier release backfilled by hand, which recorded
// no backfill, the backfill counts nothing twice, also what ingest counted since.
#[tokio::test]
async fn a_backfill_by_hand_before_counts_nothing_twice() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    stored_before_the_aggregates(&pool).await;
    backfill::run_pending(&pool, &OverviewConfig::default())
        .await
        .expect("backfill by hand");
    sqlx::raw_sql("truncate backfills")
        .execute(&pool)
        .await
        .expect("forget the recorded backfills");
    ingest(start_service(pool.clone()).await, FIRST).await;
    let kept = aggregates(&pool).await;

    let complete = backfill::run_pending(&pool, &OverviewConfig::default())
        .await
        .expect("backfill");

    assert!(complete);
    assert_eq!(aggregates(&pool).await, kept);
    assert_eq!(kept.0[0], (FIRST.into(), "lint".into(), "check".into(), 2));
    assert_eq!(recorded(&pool).await, complete_after(SECOND));
}
