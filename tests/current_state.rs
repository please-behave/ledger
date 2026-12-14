mod support {
    pub mod http_post;
    pub mod http_response;
    pub mod migrated;
    pub mod platform_sync;
    pub mod postgres;
}

use ledger::{database, http};
use serde_json::json;
use sqlx::PgPool;
use std::net::SocketAddr;
use support::http_post::post;
use support::migrated::migrated_pool;
use support::platform_sync::{access, inventory_entry, post_sync, sync_now, user};
use support::postgres::postgres;
use tokio::net::TcpListener;

const REPOSITORY: &str = "github.com/owner/name";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const OTHER_COMMIT: &str = "89abcdef0123456789abcdef0123456789abcdef";

async fn start_service(pool: PgPool) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(http::run(listener, pool));
    address
}

async fn submit(address: SocketAddr, path: &'static str, body: serde_json::Value) -> u16 {
    let body = body.to_string();
    tokio::task::spawn_blocking(move || post(address, path, &body))
        .await
        .expect("the request finishes")
        .0
}

async fn release(address: SocketAddr, version: &str) {
    let fact = json!({
        "repository": REPOSITORY, "version": version, "commit": COMMIT,
        "sender": "ci", "auth_method": "api_key"
    });
    assert_eq!(submit(address, "/v1/facts/releases", fact).await, 201);
}

async fn deploy(address: SocketAddr, version: &str) {
    let fact = json!({
        "target": "production", "repository": REPOSITORY, "version": version,
        "sender": "ci", "auth_method": "api_key"
    });
    assert_eq!(submit(address, "/v1/facts/deployments", fact).await, 201);
}

async fn current_releases(pool: &PgPool) -> Vec<(String, String)> {
    sqlx::query_as("select repository, version from repository_current_releases order by 1")
        .fetch_all(pool)
        .await
        .expect("read the current releases")
}

async fn current_deployments(pool: &PgPool) -> Vec<(String, String, Option<String>)> {
    sqlx::query_as(
        "select repository, target_name, version from repository_current_deployments order by 1, 2",
    )
    .fetch_all(pool)
    .await
    .expect("read the current deployments")
}

async fn current_heads(pool: &PgPool) -> Vec<(String, String)> {
    sqlx::query_as("select name, commit_sha from repository_current_heads order by 1")
        .fetch_all(pool)
        .await
        .expect("read the current heads")
}

// @verifies REQ-0103, REQ-0105: the newest release and the current deployment are kept at ingest, an older one does not replace them, and the reads answer from them.
#[tokio::test(flavor = "multi_thread")]
async fn ingest_keeps_the_newest_release_and_current_deployment() {
    let postgres = postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    sqlx::query("insert into deployment_targets (owner, name) values ('ci', 'production')")
        .execute(&pool)
        .await
        .expect("register the target");

    release(address, "1.0.0").await;
    release(address, "1.1.0").await;
    deploy(address, "1.0.0").await;
    deploy(address, "1.1.0").await;
    let expected = [(REPOSITORY.to_string(), "1.1.0".to_string())];
    assert_eq!(current_releases(&pool).await, expected);
    assert_eq!(
        current_deployments(&pool).await,
        [(
            REPOSITORY.to_string(),
            "production".to_string(),
            Some("1.1.0".to_string())
        )]
    );

    sqlx::query("update repository_current_releases set received_at = now() + interval '1 hour'")
        .execute(&pool)
        .await
        .expect("make the kept release the newer one");
    sqlx::query(
        "update repository_current_deployments set received_at = now() + interval '1 hour'",
    )
    .execute(&pool)
    .await
    .expect("make the kept deployment the newer one");
    release(address, "1.2.0").await;
    deploy(address, "1.0.0").await;
    assert_eq!(current_releases(&pool).await, expected);
    assert_eq!(
        current_deployments(&pool).await[0].2.as_deref(),
        Some("1.1.0")
    );
}

// @verifies REQ-0103: the newest head is kept at ingest, and an older observation does not replace it.
#[tokio::test(flavor = "multi_thread")]
async fn a_sync_keeps_the_newest_head_whatever_the_order_of_observations() {
    let postgres = postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let now = sync_now() - chrono::Duration::hours(1);
    let entry = inventory_entry(
        "name",
        false,
        &access("all", now, &[user(1, "pull", false)]),
    );
    let head = |commit: &str, minutes: i64| {
        json!({
            "name": "name", "branch": "main", "commit_sha": commit,
            "committed_at": now - chrono::Duration::hours(1),
            "observed_at": now - chrono::Duration::minutes(minutes)
        })
    };

    post_sync(
        address,
        "owner/*",
        now,
        std::slice::from_ref(&entry),
        &[head(COMMIT, 10)],
    )
    .await;
    post_sync(
        address,
        "owner/*",
        now + chrono::Duration::minutes(1),
        std::slice::from_ref(&entry),
        &[head(OTHER_COMMIT, 20)],
    )
    .await;
    assert_eq!(
        current_heads(&pool).await,
        [("name".to_string(), COMMIT.to_string())]
    );
    post_sync(
        address,
        "owner/*",
        now + chrono::Duration::minutes(2),
        &[entry],
        &[head(OTHER_COMMIT, 5)],
    )
    .await;
    assert_eq!(
        current_heads(&pool).await,
        [("name".to_string(), OTHER_COMMIT.to_string())]
    );
}

// @verifies REQ-0104, REQ-0105: the backfill writes the newest release, deployment and head from history, can run again and replaces nothing newer.
#[tokio::test(flavor = "multi_thread")]
async fn the_backfill_reproduces_the_current_state_and_runs_again() {
    let postgres = postgres().await;
    let pool = migrated_pool(&postgres).await;
    sqlx::raw_sql("insert into release_facts (repository, version, commit_sha, sender, auth_method, received_at)
         values ('github.com/owner/name', '2.0.0', '0123456789abcdef0123456789abcdef01234567', 'ci', 'api_key', '2026-01-02T00:00:00Z'),
                ('github.com/owner/name', '1.0.0', '0123456789abcdef0123456789abcdef01234567', 'ci', 'api_key', '2026-01-01T00:00:00Z'),
                ('github.com/owner/other', '0.1.0', '0123456789abcdef0123456789abcdef01234567', 'ci', 'api_key', '2026-01-01T00:00:00Z');
         insert into deployment_targets (owner, name) values ('ci', 'production'), ('ci', 'staging');
         insert into deployment_events (sender, target_name, repository, version, auth_method, received_at)
         values ('ci', 'production', 'github.com/owner/name', '2.0.0', 'api_key', '2026-01-02T00:00:00Z'),
                ('ci', 'production', 'github.com/owner/name', '1.0.0', 'api_key', '2026-01-01T00:00:00Z'),
                ('ci', 'staging', 'github.com/owner/name', '1.0.0', 'api_key', '2026-01-01T00:00:00Z');
         insert into repository_head_observations
             (platform, host, owner, name, sender, branch, commit_sha, committed_at, observed_at)
         values ('github', 'github.com', 'owner', 'name', 's', 'main', '89abcdef0123456789abcdef0123456789abcdef', now(), '2026-01-01T00:00:00Z'),
                ('github', 'github.com', 'owner', 'name', 's', 'main', '0123456789abcdef0123456789abcdef01234567', now(), '2026-01-02T00:00:00Z'),
                ('github', 'github.com', 'owner', 'other', 's', 'main', '0123456789abcdef0123456789abcdef01234567', now(), '2026-01-01T00:00:00Z');")
    .execute(&pool)
    .await
    .expect("store history");

    assert_eq!(
        database::backfill_current_releases(&pool)
            .await
            .expect("releases"),
        2
    );
    assert_eq!(
        database::backfill_current_deployments(&pool)
            .await
            .expect("deployments"),
        1
    );
    assert_eq!(
        ledger::platform_facts::backfill_current_heads(&pool)
            .await
            .expect("heads"),
        2
    );
    let versions: Vec<String> = current_releases(&pool)
        .await
        .into_iter()
        .map(|row| row.1)
        .collect();
    assert_eq!(versions, ["2.0.0", "0.1.0"].map(String::from)[..]);
    let deployed: Vec<_> = current_deployments(&pool)
        .await
        .into_iter()
        .map(|row| (row.1, row.2))
        .collect();
    assert_eq!(
        deployed,
        [
            ("production".to_string(), Some("2.0.0".to_string())),
            ("staging".to_string(), Some("1.0.0".to_string()))
        ]
    );
    let heads = current_heads(&pool).await;
    assert_eq!(heads.len(), 2);
    assert!(heads.iter().all(|head| head.1 == COMMIT));

    sqlx::query(
        "update repository_current_releases set received_at = now() where version = '2.0.0'",
    )
    .execute(&pool)
    .await
    .expect("make a kept release newer than the history");
    database::backfill_current_releases(&pool)
        .await
        .expect("again");
    database::backfill_current_deployments(&pool)
        .await
        .expect("again");
    ledger::platform_facts::backfill_current_heads(&pool)
        .await
        .expect("again");
    assert_eq!(current_releases(&pool).await.len(), 2);
    assert_eq!(current_heads(&pool).await, heads);
}
