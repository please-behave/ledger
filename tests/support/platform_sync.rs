use super::http_post::post;
use chrono::SubsecRound;
use serde_json::{Value, json};
use std::net::SocketAddr;

// The platform-sync contract accepts UTC with `Z` and at most 6 fractional digits, while
// `Utc::now()` carries nanoseconds on Linux.
pub fn sync_now() -> chrono::DateTime<chrono::Utc> {
    chrono::Utc::now().trunc_subsecs(6)
}

pub fn user(id: i64, permission: &str, administrator: bool) -> Value {
    json!({ "id": id, "permission": permission, "administrator": administrator })
}

pub fn access(coverage: &str, read_at: chrono::DateTime<chrono::Utc>, users: &[Value]) -> Value {
    json!({ "coverage": coverage, "read_at": read_at, "users": users })
}

pub fn inventory_entry(name: &str, archived: bool, access: &Value) -> Value {
    json!({
        "name": name, "default_branch": "main", "archived": archived, "fork": false,
        "last_activity_at": null, "access": access
    })
}

pub fn sync_body(
    scope: &str,
    completed_at: chrono::DateTime<chrono::Utc>,
    inventory: &[Value],
    heads: &[Value],
) -> Value {
    json!({
        "sender": "github-collector", "platform": "github", "host": "github.com", "scope": scope,
        "completed_at": completed_at, "inventory": inventory, "heads": heads
    })
}

pub async fn post_sync_body(address: SocketAddr, body: &Value) -> (u16, String) {
    let body = body.to_string();
    tokio::task::spawn_blocking(move || post(address, "/v1/facts/platform-syncs", &body))
        .await
        .expect("the request finishes")
}

pub async fn post_sync(
    address: SocketAddr,
    scope: &str,
    completed_at: chrono::DateTime<chrono::Utc>,
    inventory: &[Value],
    heads: &[Value],
) {
    let body = sync_body(scope, completed_at, inventory, heads);
    let (status, receipt) = post_sync_body(address, &body).await;
    assert_eq!(status, 204, "{receipt}");
}
