mod support {
    pub mod bare_envelope;
    pub mod envelope;
    pub mod http_get;
    pub mod http_get_as;
    pub mod http_post;
    pub mod http_response;
    pub mod migrated;
    pub mod open_repositories;
    pub mod postgres;
}

use ledger::http;
use serde_json::Value;
use sqlx::PgPool;
use std::net::SocketAddr;
use support::bare_envelope::bare_attestation_envelope as envelope;
use support::http_get::get;
use support::http_post::post;
use support::migrated::{migrated_pool, migrated_postgres};
use support::open_repositories::open_repositories;
use tokio::net::TcpListener;

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const REPOSITORY: &str = "github.com/owner/name";

async fn start_service(pool: PgPool) -> SocketAddr {
    open_repositories(&pool).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(http::run(listener, pool));
    address
}

async fn ingest(address: SocketAddr, envelope: Value) -> String {
    let body = envelope.to_string();
    let (status, body) =
        tokio::task::spawn_blocking(move || post(address, "/v1/attestations", &body))
            .await
            .expect("the request finishes");
    assert_eq!(status, 201, "{body}");
    let body: Value = serde_json::from_str(&body).expect("a JSON body");
    body["id"].as_str().expect("the id").to_string()
}

async fn latest(address: SocketAddr) -> Vec<(String, String)> {
    let (status, body) =
        tokio::task::spawn_blocking(move || get(address, "/v1/attestations/latest"))
            .await
            .expect("the request finishes");
    assert_eq!(status, 200, "{body}");
    let entries: Vec<Value> = serde_json::from_str(&body).expect("a JSON array");
    entries
        .iter()
        .map(|entry| {
            (
                entry["repository"]
                    .as_str()
                    .expect("repository")
                    .to_string(),
                entry["id"].as_str().expect("id").to_string(),
            )
        })
        .collect()
}

async fn current(pool: &PgPool) -> Vec<(String, Vec<String>, Option<String>, String)> {
    sqlx::query_as(
        "select (select name from repositories where id = repository_id), execution_points, context,
                attestation_id::text
         from repository_current_attestations
         order by 1, execution_points, context nulls first",
    )
    .fetch_all(pool)
    .await
    .expect("read the current attestations")
}

// @verifies REQ-0100, REQ-0102: the newest attestation with a commit of each combination is kept at ingest and the latest read answers from it.
#[tokio::test(flavor = "multi_thread")]
async fn ingest_keeps_the_newest_attestation_of_each_combination() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;

    ingest(address, envelope(REPOSITORY, &["check"], COMMIT, &["PASS"])).await;
    let second = ingest(address, envelope(REPOSITORY, &["check"], COMMIT, &["PASS"])).await;
    let build = ingest(address, envelope(REPOSITORY, &["build"], COMMIT, &["PASS"])).await;
    let mut hook = envelope(REPOSITORY, &["pre-commit"], COMMIT, &["PASS"]);
    hook["attestation"]
        .as_object_mut()
        .unwrap()
        .remove("commit");
    ingest(address, hook).await;

    let rows = current(&pool).await;
    let kept: Vec<&str> = rows.iter().map(|row| row.3.as_str()).collect();
    assert_eq!(kept, [build.as_str(), second.as_str()]);
    assert_eq!(
        latest(address).await,
        [REPOSITORY, REPOSITORY]
            .map(String::from)
            .into_iter()
            .zip([build, second])
            .collect::<Vec<_>>()
    );
}

// @verifies REQ-0100: an older attestation does not replace a newer one.
#[tokio::test(flavor = "multi_thread")]
async fn an_older_attestation_does_not_replace_a_newer_one() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;

    let first = ingest(address, envelope(REPOSITORY, &["check"], COMMIT, &["PASS"])).await;
    sqlx::query(
        "update repository_current_attestations set received_at = now() + interval '1 hour'",
    )
    .execute(&pool)
    .await
    .expect("make the kept attestation the newer one");
    ingest(address, envelope(REPOSITORY, &["check"], COMMIT, &["PASS"])).await;

    assert_eq!(current(&pool).await[0].3, first);
}
