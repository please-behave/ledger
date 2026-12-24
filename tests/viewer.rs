mod support {
    pub mod http_get_as;
    pub mod http_post;
    pub mod http_response;
    pub mod migrated;
    pub mod postgres;
}

use ledger::http;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::net::SocketAddr;
use support::http_get_as::get_as;
use support::http_post::post;
use support::migrated::{migrated_pool, migrated_postgres};
use tokio::net::TcpListener;

const ACCESS: &str = "/v1/viewer/access";

async fn start_service(pool: PgPool) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(http::run(listener, pool));
    address
}

async fn read(address: SocketAddr, path: &'static str, headers: &[(&str, &str)]) -> (u16, String) {
    let headers: Vec<(String, String)> = headers
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    tokio::task::spawn_blocking(move || {
        let headers: Vec<(&str, &str)> = headers
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        get_as(address, path, &headers)
    })
    .await
    .expect("the request finishes")
}

async fn eligible(address: SocketAddr, viewer: &str) -> bool {
    let (status, body) = read(address, ACCESS, &[("X-Viewer-Id", viewer)]).await;
    assert_eq!(status, 200);
    let body: Value = serde_json::from_str(&body).expect("a JSON body");
    let mut expected = json!({ "eligible": body["eligible"], "time_zone": "UTC" });
    if let Some(version) = option_env!("LEDGER_VERSION") {
        expected["ledger_version"] = json!(version);
    }
    assert_eq!(body, expected);
    body["eligible"].as_bool().expect("a boolean")
}

fn user(id: i64, permission: &str, administrator: bool) -> Value {
    json!({ "id": id, "permission": permission, "administrator": administrator })
}

async fn report(address: SocketAddr, name: &str, coverage: &str, read_at: &str, users: &[Value]) {
    let body = json!({
        "sender": "github-collector",
        "platform": "github",
        "host": "github.com",
        "scope": format!("owner/{name}"),
        "completed_at": timestamp(chrono::Utc::now()),
        "inventory": [{
            "name": name,
            "default_branch": "main",
            "archived": false,
            "fork": false,
            "last_activity_at": null,
            "access": { "coverage": coverage, "read_at": read_at, "users": users }
        }],
        "heads": []
    })
    .to_string();
    let (status, _) =
        tokio::task::spawn_blocking(move || post(address, "/v1/facts/platform-syncs", &body))
            .await
            .expect("the request finishes");
    assert_eq!(status, 204);
}

fn timestamp(time: chrono::DateTime<chrono::Utc>) -> String {
    time.to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
}

fn hours_ago(hours: i64) -> String {
    timestamp(chrono::Utc::now() - chrono::TimeDelta::hours(hours))
}

// @verifies REQ-0078: a read without exactly one valid viewer is rejected, any valid viewer is served.
#[tokio::test]
async fn rejects_a_read_without_a_valid_viewer() {
    let database = migrated_postgres().await;
    let address = start_service(migrated_pool(&database).await).await;

    for path in ["/v1/attestations/latest", "/v1/rules", ACCESS] {
        assert_eq!(read(address, path, &[]).await.0, 400, "{path}");
    }
    for viewer in [
        "",
        "0",
        "-1",
        "+1",
        "01",
        "1.0",
        "abc",
        "9223372036854775808",
    ] {
        let headers = [("X-Viewer-Id", viewer)];
        assert_eq!(read(address, ACCESS, &headers).await.0, 400, "{viewer:?}");
    }
    let twice = [("X-Viewer-Id", "1"), ("X-Viewer-Id", "1")];
    assert_eq!(read(address, ACCESS, &twice).await.0, 400);

    let valid = [("X-Viewer-Id", "9223372036854775807")];
    assert_eq!(
        read(address, "/v1/attestations/latest", &valid).await.0,
        200
    );
    assert_eq!(read(address, "/healthz", &[]).await.0, 200);
}

// @verifies REQ-0079: a viewer without stored access is not eligible, and only a build of a release names its version.
#[tokio::test]
async fn an_unknown_viewer_is_not_eligible() {
    let database = migrated_postgres().await;
    let address = start_service(migrated_pool(&database).await).await;

    assert!(!eligible(address, "42").await);
    report(
        address,
        "name",
        "all",
        &hours_ago(1),
        &[user(7, "pull", false)],
    )
    .await;
    assert!(!eligible(address, "42").await);
}

// @verifies REQ-0079: collaborators of fully covered repositories and administrators are eligible.
#[tokio::test]
async fn collaborators_and_administrators_are_eligible() {
    let database = migrated_postgres().await;
    let address = start_service(migrated_pool(&database).await).await;

    let private = [user(1, "pull", false), user(2, "admin", true)];
    report(address, "private", "all", &hours_ago(1), &private).await;
    report(
        address,
        "public",
        "administrators",
        &hours_ago(1),
        &[user(3, "admin", true)],
    )
    .await;
    assert!(eligible(address, "1").await);
    assert!(eligible(address, "2").await);
    assert!(eligible(address, "3").await);
}

// @verifies REQ-0079: a listed viewer is eligible whatever the access covers, a public repository grants nothing to others.
#[tokio::test]
async fn only_listed_viewers_are_eligible() {
    let database = migrated_postgres().await;
    let address = start_service(migrated_pool(&database).await).await;

    report(
        address,
        "public",
        "administrators",
        &hours_ago(1),
        &[user(5, "push", false)],
    )
    .await;
    assert!(eligible(address, "5").await);
    assert!(!eligible(address, "6").await);
}

// @verifies REQ-0079: stale access grants nothing and refreshed access grants again.
#[tokio::test]
async fn stale_access_does_not_make_a_viewer_eligible() {
    let database = migrated_postgres().await;
    let address = start_service(migrated_pool(&database).await).await;

    report(
        address,
        "name",
        "all",
        &hours_ago(25),
        &[user(1, "pull", false)],
    )
    .await;
    assert!(!eligible(address, "1").await);
    report(
        address,
        "name",
        "all",
        &hours_ago(23),
        &[user(1, "pull", false)],
    )
    .await;
    assert!(eligible(address, "1").await);
}

// @verifies REQ-0079: a viewer needs one fresh repository, however many stale ones list them.
#[tokio::test]
async fn one_fresh_repository_is_enough() {
    let database = migrated_postgres().await;
    let address = start_service(migrated_pool(&database).await).await;

    report(
        address,
        "old",
        "all",
        &hours_ago(48),
        &[user(1, "pull", false)],
    )
    .await;
    assert!(!eligible(address, "1").await);
    report(
        address,
        "new",
        "all",
        &hours_ago(1),
        &[user(1, "pull", false)],
    )
    .await;
    assert!(eligible(address, "1").await);
}

// @verifies REQ-0079: access of a repository the platform no longer lists grants nothing.
#[tokio::test]
async fn access_of_a_gone_repository_is_ignored() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;

    report(
        address,
        "name",
        "all",
        &hours_ago(1),
        &[user(1, "pull", false)],
    )
    .await;
    sqlx::query(
        "update repository_inventory set gone_at = last_seen_at + interval '1 second', gone_sender = 'github-collector'",
    )
    .execute(&pool)
    .await
    .expect("mark the repository gone");
    assert!(!eligible(address, "1").await);
}
