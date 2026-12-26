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
use support::http_post::post;
use support::migrated::{migrated_pool, migrated_postgres};
use support::platform_sync::{
    access, inventory_entry, post_sync, post_sync_body, sync_body, sync_now, user,
};
use tokio::net::TcpListener;

const ROUTE: &str = "/v1/policy-bindings";
const REMOVE: &str = "/v1/policy-bindings/remove";
const OWNER_QUERY: &str = "/v1/policy-bindings?platform=github&host=github.com&owner=acme";
const SOURCE: &str = "github.com/policies/governance";
const REF: &str = "refs/heads/main";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

async fn start(pool: PgPool) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(http::run(listener, pool));
    address
}

async fn sync_owner(
    address: SocketAddr,
    owner: &str,
    completed_at: DateTime<Utc>,
    read_at: DateTime<Utc>,
) {
    let collaborators = access(
        "all",
        completed_at,
        &[user(5, "admin", true), user(6, "admin", true)],
    );
    let mut body = sync_body(
        &format!("{owner}/*"),
        completed_at,
        &[inventory_entry("app", false, &collaborators)],
        &[],
    );
    body["owner_administrators"] = json!({ "coverage": "known", "read_at": read_at, "users": [5] });
    assert_eq!(post_sync_body(address, &body).await.0, 204);
}

fn binding(path: &str) -> Value {
    json!({
        "sender": "cockpit",
        "owner": { "platform": "github", "host": "github.com", "owner": "acme" },
        "policy": { "source": SOURCE, "path": path, "ref": REF },
        "actor": "5", "actor_name": "Ada"
    })
}

async fn submit(address: SocketAddr, route: &'static str, request: Value) -> (u16, String) {
    tokio::task::spawn_blocking(move || post(address, route, &request.to_string()))
        .await
        .expect("write completes")
}

async fn get(address: SocketAddr, route: String, viewer: &'static str) -> (u16, String) {
    tokio::task::spawn_blocking(move || get_as(address, &route, &[("X-Viewer-Id", viewer)]))
        .await
        .expect("read completes")
}

async fn read(address: SocketAddr, suffix: &str, viewer: &'static str) -> Value {
    let (status, body) = get(address, format!("{OWNER_QUERY}{suffix}"), viewer).await;
    assert_eq!(status, 200, "{body}");
    serde_json::from_str(&body).expect("binding response")
}

async fn register(address: SocketAddr, path: &str, branch_ref: &str, version: &str, commit: &str) {
    let (status, body) = submit(
        address,
        "/v1/policy-registrations",
        json!({
            "sender": SOURCE, "ref": branch_ref,
            "policies": [{
                "source": SOURCE, "path": path, "version": version, "commit": commit,
                "document": {
                    "kind": "please-behave/policy", "format": 2, "version": version,
                    "classes": {}, "assignments": []
                }
            }]
        }),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).expect("receipt")["outcomes"][0]["outcome"],
        "created"
    );
}

// @verifies REQ-0093, REQ-0094, REQ-0095: an owner administrator can change a binding and see its history.
#[tokio::test]
async fn binds_before_registration_and_follows_the_last_registration_on_the_bound_branch() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start(pool).await;
    let now = sync_now();
    sync_owner(address, "acme", now, now).await;
    sync_owner(address, "stale", now, now - TimeDelta::days(3)).await;
    let unrelated = access("all", now, &[user(7, "pull", false)]);
    post_sync(
        address,
        "unrelated/*",
        now,
        &[inventory_entry("app", false, &unrelated)],
        &[],
    )
    .await;

    let request = binding(".");
    let mut non_admin = request.clone();
    non_admin["actor"] = json!("6");
    let mut stale = request.clone();
    stale["owner"]["owner"] = json!("stale");
    for denied in [non_admin, stale] {
        assert_eq!(submit(address, ROUTE, denied.clone()).await.0, 403);
        assert_eq!(submit(address, REMOVE, denied).await.0, 403);
    }

    assert_eq!(submit(address, REMOVE, request.clone()).await.0, 204);
    assert_eq!(submit(address, ROUTE, request.clone()).await.0, 204);
    let mut renamed = request.clone();
    renamed["actor_name"] = json!("Ada after rename");
    assert_eq!(submit(address, ROUTE, renamed.clone()).await.0, 204);
    let first = read(address, "", "5").await;
    assert_eq!(first["viewer_administers_owner"], true);
    assert_eq!(first["bindings"][0]["registration"], Value::Null);
    assert_eq!(first["bindings"][0]["policy"], request["policy"]);
    assert_eq!(first["bindings"][0]["actor"], "5");
    assert_eq!(first["bindings"][0]["actor_name"], "Ada");
    assert_eq!(
        first["bindings"][0]["occurred_at"],
        first["history"][0]["occurred_at"]
    );
    assert_eq!(first["history"].as_array().expect("events").len(), 1);
    assert_eq!(first["history"][0]["event"], "bound");
    assert_eq!(
        read(address, "", "6").await["viewer_administers_owner"],
        false
    );
    assert_eq!(
        read(address, "", "7").await,
        json!({"bindings": [], "history": [], "next_before": null, "viewer_administers_owner": false})
    );

    register(address, ".", REF, "1.10.0", COMMIT).await;
    let other_commit = "a".repeat(40);
    register(address, ".", REF, "1.9", &other_commit).await;
    register(address, ".", "refs/heads/other", "9.0", &other_commit).await;
    register(address, "different", REF, "8.0", &other_commit).await;
    let current = read(address, "", "6").await;
    let registration = &current["bindings"][0]["registration"];
    assert_eq!(registration["version"], "1.9");
    assert_eq!(registration["commit"], other_commit);
    assert!(registration["registration"].is_string());
    let registered_at: DateTime<Utc> =
        serde_json::from_value(registration["registered_at"].clone()).expect("registration time");
    assert!(registered_at >= now);

    assert_eq!(submit(address, REMOVE, renamed.clone()).await.0, 204);
    assert_eq!(submit(address, REMOVE, renamed).await.0, 204);
    let page = read(address, "&limit=1", "5").await;
    assert_eq!(page["bindings"], json!([]));
    assert_eq!(page["history"][0]["event"], "unbound");
    assert_eq!(page["history"][0]["actor"], "5");
    assert_eq!(page["history"][0]["actor_name"], "Ada after rename");
    assert_eq!(page["next_before"], page["history"][0]["id"]);
    let before = page["next_before"].as_str().expect("cursor");
    let second = read(address, &format!("&limit=1&before={before}"), "5").await;
    assert_eq!(second["history"], first["history"]);
    assert_eq!(second["next_before"], Value::Null);
    assert_eq!(
        read(address, "&before=9223372036854775807", "5").await["history"],
        json!([])
    );
}

// @verifies REQ-0093, REQ-0094: validation and the per-owner active limit hold for concurrent writes.
#[tokio::test]
async fn validates_binding_inputs_and_serializes_owner_changes() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start(pool.clone()).await;
    let now = sync_now();
    sync_owner(address, "acme", now, now).await;
    sync_owner(address, "other", now, now).await;
    for (field, invalid) in [
        ("source", "https://github.com/policies/governance"),
        ("path", "../outside"),
        ("ref", "refs/tags/main"),
    ] {
        let mut invalid_request = binding(".");
        invalid_request["policy"][field] = json!(invalid);
        assert_eq!(
            submit(address, ROUTE, invalid_request).await.0,
            400,
            "{field}"
        );
    }
    let mut invalid_actor = binding(".");
    invalid_actor["actor"] = json!("9223372036854775808");
    assert_eq!(submit(address, ROUTE, invalid_actor).await.0, 400);
    for suffix in ["&limit=0", "&before=0", "&owner=other", "&unknown=1"] {
        assert_eq!(
            get(address, format!("{OWNER_QUERY}{suffix}"), "5").await.0,
            400
        );
    }

    sqlx::query(
        "insert into policy_binding_events
             (platform, host, owner, source, path, ref, event, actor_id, actor_name,
              repository_id)
         select $1, $2, $3, $4, 'policy-' || n, $5, 'bound', $6, $7, identify_repository($4)
         from generate_series(1, 99) as n",
    )
    .bind("github")
    .bind("github.com")
    .bind("acme")
    .bind(SOURCE)
    .bind(REF)
    .bind(5_i64)
    .bind("Ada")
    .execute(&pool)
    .await
    .expect("seed existing bindings");

    let (left, right) = tokio::join!(
        submit(address, ROUTE, binding("left")),
        submit(address, ROUTE, binding("right")),
    );
    let mut statuses = [left.0, right.0];
    statuses.sort_unstable();
    assert_eq!(statuses, [204, 409]);
    let (winner, loser) = if left.0 == 204 {
        ("left", "right")
    } else {
        ("right", "left")
    };
    assert_eq!(submit(address, ROUTE, binding(winner)).await.0, 204);
    let mut other = binding(winner);
    other["owner"]["owner"] = json!("other");
    assert_eq!(submit(address, ROUTE, other).await.0, 204);
    assert_eq!(submit(address, REMOVE, binding(winner)).await.0, 204);
    let (first, second) = tokio::join!(
        submit(address, ROUTE, binding(loser)),
        submit(address, ROUTE, binding(loser)),
    );
    assert_eq!([first.0, second.0], [204, 204]);
    let page = read(address, "&limit=200", "5").await;
    assert_eq!(page["bindings"].as_array().expect("bindings").len(), 100);
    assert_eq!(page["history"].as_array().expect("events").len(), 102);
}
