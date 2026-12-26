mod support {
    pub mod http_get_as;
    pub mod http_post;
    pub mod http_response;
    pub mod migrated;
    pub mod platform_sync;
    pub mod postgres;
}

use ledger::http;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::net::SocketAddr;
use support::http_get_as::get_as;
use support::http_post::post;
use support::migrated::{migrated_pool, migrated_postgres};
use support::platform_sync::{
    access, inventory_entry, post_sync, post_sync_body, sync_body, sync_now, user,
};
use tokio::net::TcpListener;

const COLLABORATOR: i64 = 1;
const STRANGER: i64 = 2;
const OWNER: i64 = 3;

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
    let now = sync_now();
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
                .map(|id| user(*id, "pull", false))
                .collect();
            let mut value = inventory_entry(entry.name, false, &access("all", read_at, &users));
            if let Some(public) = entry.public {
                value["public"] = json!(public);
            }
            value
        })
        .collect();
    post_sync(address, &format!("{owner}/*"), now, &inventory, &[]).await;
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
    let database = migrated_postgres().await;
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

// @verifies REQ-0186, REQ-0059, REQ-0080: a repository that the last sync no longer found is visible
// to administrators of its owner alone, public or not, and in the overview only on request.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_repository_is_visible_to_owner_administrators_on_request() {
    let (address, _pool, _database) = service().await;
    let first = sync_now() - chrono::TimeDelta::minutes(2);
    let listed = |name: &str, public: bool, users: &[Value]| {
        let mut value = inventory_entry(name, false, &access("all", first, users));
        value["public"] = json!(public);
        value
    };
    let users = [user(COLLABORATOR, "admin", true)];
    let kept = listed("kept", false, &users);
    let inventory = [
        kept.clone(),
        listed("former-open", true, &users),
        listed("former-private", false, &users),
    ];
    let deleted_at = first + chrono::TimeDelta::minutes(1);
    for (completed_at, entries) in [(first, &inventory[..]), (deleted_at, &[kept][..])] {
        let mut body = sync_body("owner/*", completed_at, entries, &[]);
        body["owner_administrators"] =
            json!({ "coverage": "known", "read_at": completed_at, "users": [OWNER] });
        let (status, receipt) = post_sync_body(address, &body).await;
        assert_eq!(status, 204, "{receipt}");
    }
    let overview = async |viewer: i64, query: &'static str| {
        let path = format!("/v1/repositories/overview{query}");
        let (status, body) = tokio::task::spawn_blocking(move || {
            get_as(address, &path, &[("X-Viewer-Id", &viewer.to_string())])
        })
        .await
        .expect("the request finishes");
        assert_eq!(status, 200, "{body}");
        let body: Value = serde_json::from_str(&body).expect("JSON");
        body["repositories"]
            .as_array()
            .expect("entries")
            .iter()
            .map(|entry| {
                let deleted: Option<chrono::DateTime<chrono::Utc>> = entry["deleted_at"]
                    .as_str()
                    .map(|at| at.parse().expect("a time"));
                (
                    entry["repository"].as_str().expect("key").to_owned(),
                    deleted,
                )
            })
            .collect::<Vec<_>>()
    };
    let present = [("github.com/owner/kept".to_owned(), None)];
    assert_eq!(overview(COLLABORATOR, "").await, present);
    assert_eq!(
        overview(COLLABORATOR, "?include_deleted=true").await,
        present
    );
    assert_eq!(overview(OWNER, "").await, []);
    assert_eq!(
        overview(OWNER, "?include_deleted=true").await,
        ["former-open", "former-private"]
            .map(|name| (format!("github.com/owner/{name}"), Some(deleted_at)))
    );
}

async fn read_as(address: SocketAddr, viewer: i64, path: &str) -> Value {
    let path = path.to_owned();
    let (status, body) = tokio::task::spawn_blocking(move || {
        get_as(address, &path, &[("X-Viewer-Id", &viewer.to_string())])
    })
    .await
    .expect("the request finishes");
    assert_eq!(status, 200, "{body}");
    serde_json::from_str(&body).expect("JSON")
}

async fn monitoring_events(address: SocketAddr, viewer: i64, name: &str) -> Vec<String> {
    let path = format!("/v1/repositories/monitoring-history?repository=github.com/owner/{name}");
    read_as(address, viewer, &path)
        .await
        .as_array()
        .expect("events")
        .iter()
        .map(|event| event["event"].as_str().expect("event").to_owned())
        .collect()
}

// @verifies REQ-0187, REQ-0080: a deleted repository whose number a present one carries is a former
// name of it: named on its entry, readable by its viewers, and its monitoring setting moves along.
#[tokio::test(flavor = "multi_thread")]
async fn a_renamed_repository_keeps_its_history_and_monitoring_setting() {
    let (address, _pool, _database) = service().await;
    let first = sync_now() - chrono::TimeDelta::minutes(5);
    let sync = async |minute: i64, name: &str, number: i64| {
        let users = [user(COLLABORATOR, "admin", true)];
        let mut entry = inventory_entry(name, false, &access("all", first, &users));
        entry["platform_id"] = json!(number);
        let mut other = inventory_entry(
            "unrelated",
            false,
            &access("all", first, &[user(STRANGER, "admin", true)]),
        );
        other["platform_id"] = json!(8);
        let completed_at = first + chrono::TimeDelta::minutes(minute);
        let mut body = sync_body("owner/*", completed_at, &[entry, other], &[]);
        body["owner_administrators"] =
            json!({ "coverage": "known", "read_at": completed_at, "users": [OWNER] });
        let (status, receipt) = post_sync_body(address, &body).await;
        assert_eq!(status, 204, "{receipt}");
    };
    let entries = async |viewer: i64| {
        let path = "/v1/repositories/overview?include_deleted=true";
        read_as(address, viewer, path).await["repositories"]
            .as_array()
            .expect("entries")
            .iter()
            .map(|entry| {
                (
                    entry["repository"].as_str().expect("key").to_owned(),
                    entry["former_names"].clone(),
                    entry["monitoring"].as_str().expect("mode").to_owned(),
                )
            })
            .collect::<Vec<_>>()
    };
    let entry = |name: &str, former: Value, mode: &str| {
        (format!("github.com/owner/{name}"), former, mode.to_owned())
    };

    sync(0, "before", 7).await;
    let setting = json!({
        "sender": "cockpit", "repository": "github.com/owner/before", "actor": "1",
        "actor_name": "Example", "mode": "ignored", "note": "An experiment."
    })
    .to_string();
    let (status, body) =
        tokio::task::spawn_blocking(move || post(address, "/v1/repositories/monitoring", &setting))
            .await
            .expect("the request finishes");
    assert_eq!(status, 204, "{body}");

    sync(1, "after", 7).await;
    assert_eq!(
        entries(COLLABORATOR).await,
        [entry(
            "after",
            json!(["github.com/owner/before"]),
            "ignored"
        )]
    );
    assert_eq!(entries(OWNER).await, []);
    assert_eq!(
        monitoring_events(address, COLLABORATOR, "after").await,
        ["set"]
    );
    for viewer in [COLLABORATOR, OWNER] {
        assert_eq!(
            monitoring_events(address, viewer, "before").await,
            ["clear", "set"]
        );
    }
    assert_eq!(
        monitoring_events(address, STRANGER, "before").await,
        [] as [&str; 0]
    );

    sync(2, "before", 7).await;
    assert_eq!(
        entries(COLLABORATOR).await,
        [entry(
            "before",
            json!(["github.com/owner/after"]),
            "ignored"
        )]
    );

    sync(3, "before", 9).await;
    let another = &entries(COLLABORATOR).await[0];
    assert_eq!(
        (another.0.as_str(), &another.1),
        ("github.com/owner/before", &Value::Null)
    );
    assert_eq!(
        monitoring_events(address, COLLABORATOR, "after").await,
        [] as [&str; 0]
    );
}
