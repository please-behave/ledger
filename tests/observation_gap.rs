mod support {
    pub mod envelope;
    pub mod http_get;
    pub mod http_get_as;
    pub mod http_post;
    pub mod http_response;
    pub mod migrated;
    pub mod platform_sync;
    pub mod postgres;
}

use chrono::{DateTime, Duration, Utc};
use ledger::{http, platform_facts};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::net::SocketAddr;
use std::sync::LazyLock;
use support::envelope::attestation_envelope as envelope;
use support::http_get::get;
use support::http_post::post;
use support::migrated::migrated_pool;
use support::platform_sync::{access, inventory_entry, post_sync, sync_now, user};
use support::postgres::postgres;
use tokio::net::TcpListener;

const REPOSITORY: &str = "github.com/owner/name";
const FIRST: &str = "0123456789abcdef0123456789abcdef01234567";
const SECOND: &str = "89abcdef0123456789abcdef0123456789abcdef";
const ROUNDS: i64 = 15;
const THIRD: &str = "fedcba9876543210fedcba9876543210fedcba98";

async fn start_service(pool: PgPool) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(http::run(listener, pool));
    address
}

async fn attest(address: SocketAddr, points: &[&str], commit: &str) {
    let body = envelope(REPOSITORY, points, commit, &[]).to_string();
    let (status, body) =
        tokio::task::spawn_blocking(move || post(address, "/v1/attestations", &body))
            .await
            .expect("the request finishes");
    assert_eq!(status, 201, "{body}");
}

// One time for all observations of a test, so that a case can name the time it expects.
static START: LazyLock<DateTime<Utc>> = LazyLock::new(sync_now);

fn observation_time(minutes_ago: i64) -> DateTime<Utc> {
    *START - Duration::minutes(minutes_ago)
}

fn observed(commit: &str, minutes_ago: i64) -> Value {
    json!({
        "name": "name", "branch": "main", "commit_sha": commit,
        "committed_at": sync_now() - Duration::hours(3),
        "observed_at": observation_time(minutes_ago)
    })
}

async fn observe(address: SocketAddr, heads: &[Value]) {
    for head in heads {
        let entry = inventory_entry(
            "name",
            false,
            &access("all", sync_now(), &[user(1, "pull", false)]),
        );
        post_sync(
            address,
            "owner/*",
            sync_now(),
            &[entry],
            std::slice::from_ref(head),
        )
        .await;
    }
}

async fn overview_entry(address: SocketAddr) -> Value {
    let (status, body) =
        tokio::task::spawn_blocking(move || get(address, "/v1/repositories/overview"))
            .await
            .expect("the request finishes");
    assert_eq!(status, 200, "{body}");
    let response: Value = serde_json::from_str(&body).expect("overview JSON");
    response["repositories"]
        .as_array()
        .expect("repositories")
        .iter()
        .find(|entry| entry["repository"] == REPOSITORY)
        .unwrap_or_else(|| panic!("missing {REPOSITORY} from {response}"))
        .clone()
}

// What the overview read before the gap was kept: a search of the observations after the
// evidenced head, which is the newest observation whose commit has a check attestation.
async fn gap_in_history(pool: &PgPool) -> (Option<DateTime<Utc>>, i64) {
    sqlx::query_as(
        "with evidenced as (
             select observed_at, branch, commit_sha from repository_head_observations as o
             where repository = $1 and exists (
                 select 1 from attestations a
                 where a.repository = o.repository and a.commit_sha = o.commit_sha
                   and a.execution_points @> array['check'])
             order by observed_at desc, branch desc, commit_sha desc limit 1)
         select min(o.observed_at), count(*) from repository_head_observations as o
         where o.repository = $1 and (not exists (select 1 from evidenced) or
             (o.observed_at, o.branch, o.commit_sha) > (select observed_at, branch, commit_sha from evidenced))",
    )
    .bind(REPOSITORY)
    .fetch_one(pool)
    .await
    .expect("search the history")
}

// The overview answers as the history does, and as the case expects.
async fn assert_gap(
    address: SocketAddr,
    pool: &PgPool,
    head: &str,
    since: Option<DateTime<Utc>>,
    observed_heads: i64,
) {
    let entry = overview_entry(address).await;
    assert_eq!(entry["head"]["commit"], head, "{entry}");
    assert_eq!(
        entry["head"]["direct_evidence"],
        observed_heads == 0,
        "{entry}"
    );
    assert_eq!(
        entry["observed_heads_since_evidence"], observed_heads,
        "{entry}"
    );
    // The gap is pending only for a repository that has a check at all.
    let pending = if entry["latest_check"].is_null() {
        None
    } else {
        since
    };
    assert_eq!(entry["pending_since"], json!(pending), "{entry}");
    assert_eq!(gap_in_history(pool).await, (since, observed_heads));
}

// @verifies REQ-0106: with the attestation before the observations, the overview takes the gap from the observations after the evidenced head.
#[tokio::test(flavor = "multi_thread")]
async fn the_gap_follows_an_attestation_that_arrived_before_the_observations() {
    let postgres = postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;

    attest(address, &["check"], FIRST).await;
    observe(address, &[observed(FIRST, 50)]).await;
    assert_gap(address, &pool, FIRST, None, 0).await;

    observe(address, &[observed(SECOND, 40), observed(THIRD, 30)]).await;
    assert_gap(address, &pool, THIRD, Some(observation_time(40)), 2).await;

    attest(address, &["check"], SECOND).await;
    assert_gap(address, &pool, THIRD, Some(observation_time(30)), 1).await;
}

// @verifies REQ-0106: with the observations before the attestation, the overview takes the gap from the observations after the evidenced head.
#[tokio::test(flavor = "multi_thread")]
async fn the_gap_follows_observations_that_arrived_before_the_attestation() {
    let postgres = postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;

    observe(
        address,
        &[
            observed(FIRST, 50),
            observed(SECOND, 40),
            observed(THIRD, 30),
        ],
    )
    .await;
    attest(address, &["pre-push"], FIRST).await;
    assert_gap(address, &pool, THIRD, Some(observation_time(50)), 3).await;

    attest(address, &["check"], FIRST).await;
    assert_gap(address, &pool, THIRD, Some(observation_time(40)), 2).await;

    attest(address, &["check"], THIRD).await;
    assert_gap(address, &pool, THIRD, None, 0).await;
}

// @verifies REQ-0106: observations that arrive out of order, and an older one after the evidenced head, leave the gap as the history gives it.
#[tokio::test(flavor = "multi_thread")]
async fn the_gap_survives_observations_that_arrive_out_of_order() {
    let postgres = postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;

    attest(address, &["check"], SECOND).await;
    observe(address, &[observed(THIRD, 30)]).await;
    assert_gap(address, &pool, THIRD, Some(observation_time(30)), 1).await;

    observe(address, &[observed(SECOND, 40)]).await;
    assert_gap(address, &pool, THIRD, Some(observation_time(30)), 1).await;

    observe(address, &[observed(FIRST, 50)]).await;
    assert_gap(address, &pool, THIRD, Some(observation_time(30)), 1).await;

    attest(address, &["check"], FIRST).await;
    assert_gap(address, &pool, THIRD, Some(observation_time(30)), 1).await;
}

// @verifies REQ-0106: the backfill of the gap reproduces what ingest kept, can run again and finds the gap of a repository whose facts predate it.
#[tokio::test(flavor = "multi_thread")]
async fn a_backfilled_database_answers_as_one_kept_at_ingest() {
    let postgres = postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    attest(address, &["check"], FIRST).await;
    observe(
        address,
        &[
            observed(FIRST, 50),
            observed(SECOND, 40),
            observed(THIRD, 30),
        ],
    )
    .await;
    assert_gap(address, &pool, THIRD, Some(observation_time(40)), 2).await;

    sqlx::query("truncate repository_current_evidenced_heads, repository_current_observation_gaps")
        .execute(&pool)
        .await
        .expect("clear the kept state");
    platform_facts::backfill_current_evidenced_heads(&pool)
        .await
        .expect("evidenced heads");
    for _ in 0..2 {
        assert_eq!(
            platform_facts::backfill_current_observation_gaps(&pool)
                .await
                .expect("gaps"),
            1
        );
        assert_gap(address, &pool, THIRD, Some(observation_time(40)), 2).await;
    }
}

// @verifies REQ-0106: the lock per repository makes an attestation and an observation that commit at the same time see each other, so that the evidenced head and the gap are as when one came after the other.
#[tokio::test(flavor = "multi_thread")]
async fn concurrent_attestation_and_observation_ingest_keep_the_gap_consistent() {
    let postgres = postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;

    for round in 1..=ROUNDS {
        let commit = format!("{round:040x}");
        let head = observed(&commit, ROUNDS - round + 1);
        tokio::join!(
            attest(address, &["check"], &commit),
            observe(address, std::slice::from_ref(&head)),
        );
        let evidenced: String =
            sqlx::query_scalar("select commit_sha from repository_current_evidenced_heads")
                .fetch_one(&pool)
                .await
                .expect("the evidenced head");
        assert_eq!(evidenced, commit, "round {round}");
        assert_eq!(gap_in_history(&pool).await, (None, 0), "round {round}");
        let kept: (Option<DateTime<Utc>>, i64) = sqlx::query_as(
            "select first_uncovered_at, observed_heads_since_evidence
             from repository_current_observation_gaps",
        )
        .fetch_one(&pool)
        .await
        .expect("the kept gap");
        assert_eq!(kept, (None, 0), "round {round}");
    }
}
