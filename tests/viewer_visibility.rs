mod support {
    pub mod http_get_as;
    pub mod http_post;
    pub mod http_response;
    pub mod migrated;
    pub mod postgres;
}

use chrono::SubsecRound;
use ledger::http;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::net::SocketAddr;
use support::http_get_as::get_as;
use support::http_post::post;
use support::migrated::migrated_pool;
use support::postgres::postgres;
use tokio::net::TcpListener;

const COLLABORATOR: i64 = 1;
const STRANGER: i64 = 2;

async fn start_service(pool: PgPool) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(http::run(listener, pool));
    address
}

struct Entry {
    name: &'static str,
    public: Option<bool>,
    stale: bool,
    users: Vec<i64>,
}

fn entry(name: &'static str, public: Option<bool>, users: &[i64]) -> Entry {
    Entry {
        name,
        public,
        stale: false,
        users: users.to_vec(),
    }
}

async fn sync(address: SocketAddr, owner: &str, entries: Vec<Entry>) {
    let now = chrono::Utc::now().trunc_subsecs(0);
    let inventory: Vec<Value> = entries
        .iter()
        .map(|entry| {
            let read_at = if entry.stale {
                now - chrono::TimeDelta::days(3)
            } else {
                now
            };
            let users: Vec<Value> = entry
                .users
                .iter()
                .map(|id| json!({ "id": id, "permission": "pull", "administrator": false }))
                .collect();
            let mut value = json!({
                "name": entry.name, "default_branch": "main", "archived": false, "fork": false,
                "last_activity_at": null,
                "access": { "coverage": "all", "read_at": read_at, "users": users }
            });
            if let Some(public) = entry.public {
                value["public"] = json!(public);
            }
            value
        })
        .collect();
    let body = json!({
        "sender": "github-collector", "platform": "github", "host": "github.com",
        "scope": format!("{owner}/*"), "completed_at": now, "inventory": inventory, "heads": []
    })
    .to_string();
    let (status, receipt) =
        tokio::task::spawn_blocking(move || post(address, "/v1/facts/platform-syncs", &body))
            .await
            .expect("the request finishes");
    assert_eq!(status, 204, "{receipt}");
}

async fn visible(address: SocketAddr, viewer: i64) -> Vec<String> {
    let (status, body) = tokio::task::spawn_blocking(move || {
        get_as(
            address,
            "/v1/repositories/overview",
            &[("X-Viewer-Id", &viewer.to_string())],
        )
    })
    .await
    .expect("the request finishes");
    assert_eq!(status, 200);
    let overview: Value = serde_json::from_str(&body).expect("a JSON body");
    let mut names: Vec<String> = overview["repositories"]
        .as_array()
        .expect("an array")
        .iter()
        .map(|entry| entry["repository"].as_str().expect("a name").to_owned())
        .collect();
    names.sort_unstable();
    names
}

async fn service() -> (SocketAddr, PgPool, impl Sized) {
    let database = postgres().await;
    let pool = migrated_pool(&database).await;
    (start_service(pool.clone()).await, pool, database)
}

// @verifies REQ-0080: a collaborator of a private repository sees it and nothing else of the owner.
#[tokio::test(flavor = "multi_thread")]
async fn a_collaborator_of_a_private_repository_sees_only_it() {
    let (address, _pool, _database) = service().await;
    sync(
        address,
        "owner",
        vec![
            entry("private", Some(false), &[COLLABORATOR]),
            entry("other", Some(false), &[]),
        ],
    )
    .await;
    assert_eq!(
        visible(address, COLLABORATOR).await,
        ["github.com/owner/private"]
    );
    assert_eq!(visible(address, STRANGER).await, Vec::<String>::new());
}

// @verifies REQ-0080: a collaborator of a public repository sees it.
#[tokio::test(flavor = "multi_thread")]
async fn a_collaborator_of_a_public_repository_sees_it() {
    let (address, _pool, _database) = service().await;
    sync(
        address,
        "owner",
        vec![entry("open", Some(true), &[COLLABORATOR])],
    )
    .await;
    assert_eq!(
        visible(address, COLLABORATOR).await,
        ["github.com/owner/open"]
    );
}

// @verifies REQ-0080: a public repository is visible to viewers related to its owner only.
#[tokio::test(flavor = "multi_thread")]
async fn a_public_repository_follows_the_relationship_to_the_owner() {
    let (address, _pool, _database) = service().await;
    sync(
        address,
        "owner",
        vec![
            entry("open", Some(true), &[]),
            entry("private", Some(false), &[COLLABORATOR]),
        ],
    )
    .await;
    assert_eq!(
        visible(address, COLLABORATOR).await,
        ["github.com/owner/open", "github.com/owner/private"]
    );
    assert_eq!(visible(address, STRANGER).await, Vec::<String>::new());
}

// @verifies REQ-0080: a relationship to one owner reveals nothing of another owner.
#[tokio::test(flavor = "multi_thread")]
async fn unrelated_owners_do_not_share_visibility() {
    let (address, _pool, _database) = service().await;
    sync(
        address,
        "first",
        vec![
            entry("open", Some(true), &[]),
            entry("private", None, &[COLLABORATOR]),
        ],
    )
    .await;
    sync(address, "second", vec![entry("open", Some(true), &[])]).await;
    assert_eq!(
        visible(address, COLLABORATOR).await,
        ["github.com/first/open", "github.com/first/private"]
    );
}

// @verifies REQ-0080: a repository without a stored public flag is not public.
#[tokio::test(flavor = "multi_thread")]
async fn a_repository_without_public_flag_is_not_visible_through_the_owner() {
    let (address, _pool, _database) = service().await;
    sync(
        address,
        "owner",
        vec![
            entry("unknown", None, &[]),
            entry("private", Some(false), &[COLLABORATOR]),
        ],
    )
    .await;
    assert_eq!(
        visible(address, COLLABORATOR).await,
        ["github.com/owner/private"]
    );
}

// @verifies REQ-0080: stale access establishes no relationship and lists no repository.
#[tokio::test(flavor = "multi_thread")]
async fn stale_access_grants_no_visibility() {
    let (address, _pool, _database) = service().await;
    let mut stale = entry("stale", Some(false), &[COLLABORATOR]);
    stale.stale = true;
    sync(
        address,
        "owner",
        vec![stale, entry("open", Some(true), &[])],
    )
    .await;
    assert_eq!(visible(address, COLLABORATOR).await, Vec::<String>::new());
}

// @verifies REQ-0080: access to a gone repository establishes no relationship.
#[tokio::test(flavor = "multi_thread")]
async fn a_gone_repository_establishes_no_relationship() {
    let (address, pool, _database) = service().await;
    sync(
        address,
        "owner",
        vec![
            entry("open", Some(true), &[]),
            entry("former", Some(false), &[COLLABORATOR]),
        ],
    )
    .await;
    sqlx::query(
        "update repository_inventory set gone_at = last_seen_at + interval '1 second',
             gone_sender = 'github-collector' where name = 'former'",
    )
    .execute(&pool)
    .await
    .expect("mark the repository gone");
    let seen = visible(address, COLLABORATOR).await;
    assert!(
        !seen.contains(&"github.com/owner/open".to_owned()),
        "{seen:?}"
    );
}
