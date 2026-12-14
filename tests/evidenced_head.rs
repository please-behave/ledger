mod support {
    pub mod envelope;
    pub mod http_post;
    pub mod http_response;
    pub mod migrated;
    pub mod platform_sync;
    pub mod postgres;
}

use ledger::{http, platform_facts};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::net::SocketAddr;
use support::envelope::attestation_envelope as envelope;
use support::http_post::post;
use support::migrated::migrated_pool;
use support::platform_sync::{access, inventory_entry, post_sync, sync_now, user};
use support::postgres::postgres;
use tokio::net::TcpListener;

const REPOSITORY: &str = "github.com/owner/name";
const FIRST: &str = "0123456789abcdef0123456789abcdef01234567";
const SECOND: &str = "89abcdef0123456789abcdef0123456789abcdef";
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

fn observed(commit: &str, minutes_ago: i64) -> Value {
    json!({
        "name": "name", "branch": "main", "commit_sha": commit,
        "committed_at": sync_now() - chrono::Duration::hours(3),
        "observed_at": sync_now() - chrono::Duration::minutes(minutes_ago)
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

async fn evidenced_head(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar("select commit_sha from repository_current_evidenced_heads")
        .fetch_all(pool)
        .await
        .expect("read the evidenced heads")
}

// @verifies REQ-0106: a head observation after the check attestation of its commit and an attestation after the observation both make the newest evidenced observation the evidenced head, and no older one or one without a check replaces it.
#[tokio::test(flavor = "multi_thread")]
async fn the_evidenced_head_follows_attestations_and_observations_in_either_order() {
    let postgres = postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;

    attest(address, &["check"], FIRST).await;
    observe(address, &[observed(FIRST, 50), observed(SECOND, 40)]).await;
    assert_eq!(evidenced_head(&pool).await, [FIRST]);

    attest(address, &["check"], SECOND).await;
    assert_eq!(evidenced_head(&pool).await, [SECOND]);

    attest(address, &["pre-push"], THIRD).await;
    observe(address, &[observed(THIRD, 30)]).await;
    assert_eq!(evidenced_head(&pool).await, [SECOND]);

    attest(address, &["check"], THIRD).await;
    assert_eq!(evidenced_head(&pool).await, [THIRD]);

    observe(address, &[observed(FIRST, 60)]).await;
    attest(address, &["check"], FIRST).await;
    assert_eq!(evidenced_head(&pool).await, [THIRD]);
}

// @verifies REQ-0106: the backfill writes the newest evidenced observation from the history, can run again and replaces nothing newer.
#[tokio::test(flavor = "multi_thread")]
async fn the_backfill_reproduces_the_evidenced_head_and_runs_again() {
    let postgres = postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    attest(address, &["check"], FIRST).await;
    attest(address, &["check"], SECOND).await;
    observe(
        address,
        &[
            observed(FIRST, 50),
            observed(SECOND, 40),
            observed(THIRD, 30),
        ],
    )
    .await;
    sqlx::query("truncate repository_current_evidenced_heads")
        .execute(&pool)
        .await
        .expect("clear the evidenced heads");

    assert_eq!(
        platform_facts::backfill_current_evidenced_heads(&pool)
            .await
            .expect("backfill"),
        1
    );
    assert_eq!(evidenced_head(&pool).await, [SECOND]);

    sqlx::query("update repository_current_evidenced_heads set observed_at = now()")
        .execute(&pool)
        .await
        .expect("make the kept head newer than the history");
    platform_facts::backfill_current_evidenced_heads(&pool)
        .await
        .expect("again");
    let newer: bool = sqlx::query_scalar(
        "select observed_at > now() - interval '1 minute' from repository_current_evidenced_heads",
    )
    .fetch_one(&pool)
    .await
    .expect("read");
    assert!(newer);
}
