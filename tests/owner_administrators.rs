mod support {
    pub mod http_get_as;
    pub mod http_post;
    pub mod http_response;
    pub mod migrated;
    pub mod platform_sync;
    pub mod postgres;
}

use chrono::{DateTime, TimeDelta, Utc};
use ledger::http;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::net::SocketAddr;
use support::http_get_as::get_as;
use support::migrated::{migrated_pool, migrated_postgres};
use support::platform_sync::{
    access, inventory_entry, post_sync, post_sync_body, sync_body, sync_now, user,
};
use tokio::net::TcpListener;

const VIEWER: i64 = 5;
const OTHER: i64 = 6;

async fn start_service(pool: PgPool) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(http::run(listener, pool));
    address
}

fn known(read_at: DateTime<Utc>, users: &[i64]) -> Value {
    json!({ "coverage": "known", "read_at": read_at, "users": users })
}

fn unknown(read_at: DateTime<Utc>) -> Value {
    json!({ "coverage": "unknown", "read_at": read_at })
}

// Every owner lists the viewer as a collaborator of its repository `tool`, so its entry is visible.
async fn sync_owner(
    address: SocketAddr,
    owner: &str,
    completed_at: DateTime<Utc>,
    administrators: Option<Value>,
) -> u16 {
    let listed = access("all", completed_at, &[user(VIEWER, "pull", false)]);
    let inventory = [inventory_entry("tool", false, &listed)];
    let scope = format!("{owner}/*");
    let Some(administrators) = administrators else {
        post_sync(address, &scope, completed_at, &inventory, &[]).await;
        return 204;
    };
    let mut body = sync_body(&scope, completed_at, &inventory, &[]);
    body["owner_administrators"] = administrators;
    post_sync_body(address, &body).await.0
}

async fn administers(address: SocketAddr, owner: &str) -> bool {
    let (status, body) = tokio::task::spawn_blocking(move || {
        get_as(
            address,
            "/v1/repositories/overview",
            &[("X-Viewer-Id", &VIEWER.to_string())],
        )
    })
    .await
    .expect("the request finishes");
    assert_eq!(status, 200, "{body}");
    let overview: Value = serde_json::from_str(&body).expect("json");
    let entry = overview["repositories"]
        .as_array()
        .expect("entries")
        .iter()
        .find(|entry| entry["repository"] == format!("github.com/{owner}/tool"))
        .expect("the viewer sees the repository");
    entry["viewer_administers_owner"]
        .as_bool()
        .expect("a boolean on every entry")
}

async fn stored(pool: &PgPool, owner: &str) -> Option<(String, Vec<i64>)> {
    let coverage: Option<String> =
        sqlx::query_scalar("select coverage from owner_administrators where owner = $1")
            .bind(owner)
            .fetch_optional(pool)
            .await
            .expect("read the list");
    let users = sqlx::query_scalar(
        "select user_id from owner_administrator_users where owner = $1 order by user_id",
    )
    .bind(owner)
    .fetch_all(pool)
    .await
    .expect("read the users");
    coverage.map(|coverage| (coverage, users))
}

// @verifies REQ-0087, REQ-0088: only a fresh known list that names the viewer grants administration.
#[tokio::test(flavor = "multi_thread")]
async fn only_a_fresh_known_list_naming_the_viewer_grants_administration() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool).await;
    let now = sync_now();
    let stale = now - TimeDelta::days(3);
    for (owner, administrators) in [
        ("granted", Some(known(now, &[OTHER, VIEWER]))),
        ("elsewhere", Some(known(now, &[OTHER]))),
        ("stale", Some(known(stale, &[VIEWER]))),
        ("unlisted", Some(unknown(now))),
        ("missing", None),
    ] {
        assert_eq!(sync_owner(address, owner, now, administrators).await, 204);
    }

    for (owner, expected) in [
        ("granted", true),
        ("elsewhere", false),
        ("stale", false),
        ("unlisted", false),
        ("missing", false),
    ] {
        assert_eq!(administers(address, owner).await, expected, "{owner}");
    }
}

// @verifies REQ-0086: a newer list replaces as a whole, an older or equal one and an omission change nothing.
#[tokio::test(flavor = "multi_thread")]
async fn replaces_the_list_only_with_a_newer_read() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;
    let now = sync_now();
    let earlier = now - TimeDelta::minutes(10);
    let latest = now + TimeDelta::minutes(10);

    assert_eq!(
        sync_owner(address, "acme", now, Some(known(now, &[VIEWER, OTHER]))).await,
        204
    );
    assert_eq!(
        stored(&pool, "acme").await,
        Some(("known".into(), vec![VIEWER, OTHER]))
    );

    // An older read, delivered by a later sync, is ignored.
    let later = now + TimeDelta::minutes(1);
    let older = known(earlier, &[OTHER]);
    assert_eq!(sync_owner(address, "acme", later, Some(older)).await, 204);
    assert_eq!(
        stored(&pool, "acme").await,
        Some(("known".into(), vec![VIEWER, OTHER]))
    );

    // A sync without the field leaves the list unchanged.
    let omitted = now + TimeDelta::minutes(2);
    assert_eq!(sync_owner(address, "acme", omitted, None).await, 204);
    assert_eq!(
        stored(&pool, "acme").await,
        Some(("known".into(), vec![VIEWER, OTHER]))
    );
    assert!(administers(address, "acme").await);

    // An equal read time does not replace the list either.
    let equal = now + TimeDelta::minutes(3);
    assert_eq!(
        sync_owner(address, "acme", equal, Some(known(now, &[OTHER]))).await,
        204
    );
    assert_eq!(
        stored(&pool, "acme").await,
        Some(("known".into(), vec![VIEWER, OTHER]))
    );

    // A newer read replaces it as a whole, and a newer `unknown` removes the users.
    let newer = now + TimeDelta::minutes(4);
    assert_eq!(
        sync_owner(address, "acme", newer, Some(known(newer, &[OTHER]))).await,
        204
    );
    assert_eq!(
        stored(&pool, "acme").await,
        Some(("known".into(), vec![OTHER]))
    );
    assert!(!administers(address, "acme").await);
    assert_eq!(
        sync_owner(address, "acme", latest, Some(unknown(latest))).await,
        204
    );
    assert_eq!(
        stored(&pool, "acme").await,
        Some(("unknown".into(), vec![]))
    );
}

// @verifies REQ-0086: an invalid list is rejected like any other invalid sync and nothing is stored.
#[tokio::test(flavor = "multi_thread")]
async fn rejects_invalid_owner_administrators() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;
    let now = sync_now();
    let future = now + TimeDelta::minutes(1);
    let invalid = [
        known(now, &[0]),
        known(now, &[-3]),
        known(now, &[VIEWER, VIEWER]),
        json!({"coverage": "known", "read_at": now}),
        json!({"coverage": "unknown", "read_at": now, "users": [VIEWER]}),
        json!({"coverage": "maybe", "read_at": now}),
        json!({"coverage": "known", "read_at": now, "users": ["5"]}),
        known(future, &[VIEWER]),
        json!({"coverage": "known", "read_at": now, "users": [9_223_372_036_854_775_808_u64]}),
    ];
    for administrators in invalid {
        let status = sync_owner(address, "acme", now, Some(administrators.clone())).await;
        assert_eq!(status, 400, "{administrators}");
    }
    assert_eq!(stored(&pool, "acme").await, None);

    // A sync of one repository cannot carry the list.
    let inventory = [inventory_entry("tool", false, &access("all", now, &[]))];
    let mut body = sync_body("acme/tool", now, &inventory, &[]);
    body["owner_administrators"] = known(now, &[VIEWER]);
    let (status, _) = post_sync_body(address, &body).await;
    assert_eq!(status, 400);
    assert_eq!(stored(&pool, "acme").await, None);
}
