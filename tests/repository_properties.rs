mod support {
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
use support::migrated::{migrated_pool, migrated_postgres};
use support::platform_sync::{
    access, inventory_entry, post_sync, post_sync_body, sync_body, sync_now, user,
};
use tokio::net::TcpListener;

async fn start_service(pool: PgPool) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(http::run(listener, pool));
    address
}

fn entry(name: &str, properties: Option<Value>) -> Value {
    let mut entry = inventory_entry(
        name,
        false,
        &access(
            "all",
            sync_now() - TimeDelta::days(1),
            &[user(1, "pull", false)],
        ),
    );
    if let Some(properties) = properties {
        entry["properties"] = properties;
    }
    entry
}

async fn sync(
    address: SocketAddr,
    scope: &str,
    completed_at: DateTime<Utc>,
    entries: &[Value],
    unknown: bool,
) -> u16 {
    let mut body = sync_body(scope, completed_at, entries, &[]);
    if unknown {
        body["properties_unknown"] = json!(true);
    }
    post_sync_body(address, &body).await.0
}

async fn current(pool: &PgPool, name: &str) -> Option<(Value, DateTime<Utc>, String)> {
    sqlx::query_as(
        "select properties, since, coverage from repository_properties join repository_inventory using (repository_id)
         where owner = 'acme' and name = $1",
    )
    .bind(name)
    .fetch_optional(pool)
    .await
    .expect("read the current values")
}

async fn history(pool: &PgPool, name: &str) -> Vec<(Value, String, DateTime<Utc>)> {
    sqlx::query_as(
        "select properties, coverage, observed_at from repository_property_history
         where owner = 'acme' and name = $1 order by id",
    )
    .bind(name)
    .fetch_all(pool)
    .await
    .expect("read the history")
}

// @verifies REQ-0097: first values, a change and an unchanged sync record history only for the change.
#[tokio::test(flavor = "multi_thread")]
async fn records_history_only_when_the_mapping_changes() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;
    let first = sync_now();
    let second = first + TimeDelta::minutes(1);
    let third = first + TimeDelta::minutes(2);

    let values = json!({"team": "core", "tier": ["b", "a"]});
    let sorted = json!({"team": "core", "tier": ["a", "b"]});
    let entries = [entry("tool", Some(values))];
    post_sync(address, "acme/*", first, &entries, &[]).await;
    assert_eq!(
        current(&pool, "tool").await,
        Some((sorted.clone(), first, "known".into()))
    );
    assert_eq!(
        history(&pool, "tool").await,
        vec![(sorted.clone(), "known".into(), first)]
    );

    // The same mapping with the lists in another order is not a change.
    let reordered = [entry(
        "tool",
        Some(json!({"tier": ["a", "b"], "team": "core"})),
    )];
    assert_eq!(
        sync(address, "acme/*", second, &reordered, false).await,
        204
    );
    assert_eq!(history(&pool, "tool").await.len(), 1);
    assert_eq!(current(&pool, "tool").await.expect("row").1, first);

    let changed = json!({"team": "platform"});
    let entries = [entry("tool", Some(changed.clone()))];
    assert_eq!(sync(address, "acme/*", third, &entries, false).await, 204);
    assert_eq!(
        current(&pool, "tool").await,
        Some((changed.clone(), third, "known".into()))
    );
    assert_eq!(
        history(&pool, "tool").await,
        vec![
            (sorted, "known".into(), first),
            (changed, "known".into(), third)
        ]
    );
}

// @verifies REQ-0097: a sync that did not complete after the stored values changes nothing, and an omission keeps them.
#[tokio::test(flavor = "multi_thread")]
async fn ignores_older_syncs_and_keeps_values_on_omission() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;
    let now = sync_now();
    let stored = json!({"team": "core"});

    let entries = [entry("tool", Some(stored.clone()))];
    assert_eq!(sync(address, "acme/*", now, &entries, false).await, 204);

    let older = [entry("tool", Some(json!({"team": "old"})))];
    let earlier = now - TimeDelta::minutes(5);
    assert_eq!(
        sync(address, "acme/tool", earlier, &older, false).await,
        204
    );

    let omitted = [entry("tool", None)];
    let later = now + TimeDelta::minutes(1);
    assert_eq!(sync(address, "acme/*", later, &omitted, false).await, 204);

    assert_eq!(
        current(&pool, "tool").await,
        Some((stored.clone(), now, "known".into()))
    );
    assert_eq!(history(&pool, "tool").await.len(), 1);
}

// @verifies REQ-0097: unknown values replace the mapping with an empty one and are recorded once.
#[tokio::test(flavor = "multi_thread")]
async fn records_unknown_values_as_an_empty_mapping() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;
    let now = sync_now();
    let known = json!({"team": "core"});

    let entries = [entry("tool", Some(known.clone())), entry("other", None)];
    assert_eq!(sync(address, "acme/*", now, &entries, false).await, 204);
    assert_eq!(current(&pool, "other").await, None);

    let unknown = [entry("tool", None), entry("other", None)];
    let later = now + TimeDelta::minutes(1);
    assert_eq!(sync(address, "acme/*", later, &unknown, true).await, 204);
    let again = now + TimeDelta::minutes(2);
    assert_eq!(sync(address, "acme/*", again, &unknown, true).await, 204);

    let empty = json!({});
    assert_eq!(
        current(&pool, "tool").await,
        Some((empty.clone(), later, "unknown".into()))
    );
    assert_eq!(
        history(&pool, "tool").await,
        vec![
            (known, "known".into(), now),
            (empty.clone(), "unknown".into(), later)
        ]
    );
    assert_eq!(
        history(&pool, "other").await,
        vec![(empty, "unknown".into(), later)]
    );

    // Known values after an unknown read are a change again.
    let known_again = [entry("tool", Some(json!({})))];
    let last = now + TimeDelta::minutes(3);
    assert_eq!(
        sync(address, "acme/*", last, &known_again, false).await,
        204
    );
    assert_eq!(history(&pool, "tool").await.len(), 3);
    assert_eq!(current(&pool, "tool").await.expect("row").2, "known");
}

fn text(length: usize) -> String {
    "x".repeat(length)
}

// @verifies REQ-0096: values within the bounds are accepted.
#[tokio::test(flavor = "multi_thread")]
async fn accepts_values_at_the_bounds() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;
    let now = sync_now();
    let list: Vec<String> = (0..200).map(|index| format!("{index:0>75}")).collect();
    let mut properties: serde_json::Map<String, Value> = (0..99)
        .map(|index| (format!("p{index}"), json!(text(75))))
        .collect();
    properties.insert(text(75), json!(list));

    let entries = [entry("tool", Some(Value::Object(properties)))];
    assert_eq!(sync(address, "acme/*", now, &entries, false).await, 204);
    assert_eq!(current(&pool, "tool").await.expect("row").2, "known");
}

// @verifies REQ-0096: values beyond the bounds, of another type or combined wrongly are rejected.
#[tokio::test(flavor = "multi_thread")]
async fn rejects_invalid_properties() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;
    let now = sync_now();
    let too_many: serde_json::Map<String, Value> = (0..101)
        .map(|index| (format!("p{index}"), json!("v")))
        .collect();
    let long_list: Vec<String> = (0..201).map(|index| index.to_string()).collect();
    let invalid = [
        json!({text(76): "v"}),
        json!({"": "v"}),
        json!({"team": text(76)}),
        json!({"team": ""}),
        json!({"team": [text(76)]}),
        json!({"team": [""]}),
        json!({"team": long_list}),
        json!({"team": ["a", "a"]}),
        Value::Object(too_many),
        json!({"team": 1}),
        json!({"team": true}),
        json!({"team": null}),
        json!({"team": [["a"]]}),
        json!(["team"]),
        json!(null),
    ];
    for properties in invalid {
        let entries = [entry("tool", Some(properties.clone()))];
        assert_eq!(
            sync(address, "acme/*", now, &entries, false).await,
            400,
            "{properties}"
        );
    }
    let body = r#"{"team": "a", "team": "b"}"#;
    let mut sync_json = sync_body("acme/*", now, &[entry("tool", None)], &[]).to_string();
    sync_json = sync_json.replacen(
        r#""access""#,
        &format!(r#""properties":{body},"access""#),
        1,
    );
    let (status, _) = tokio::task::spawn_blocking(move || {
        support::http_post::post(address, "/v1/facts/platform-syncs", &sync_json)
    })
    .await
    .expect("the request finishes");
    assert_eq!(status, 400, "duplicate property name");

    let with_mapping = [entry("tool", Some(json!({"team": "core"})))];
    assert_eq!(sync(address, "acme/*", now, &with_mapping, true).await, 400);
    let plain = [entry("tool", None)];
    assert_eq!(sync(address, "acme/tool", now, &plain, true).await, 400);
    let mut body = sync_body("acme/*", now, &plain, &[]);
    body["properties_unknown"] = json!(false);
    assert_eq!(post_sync_body(address, &body).await.0, 400);

    let stored: i64 = sqlx::query_scalar("select count(*) from repository_properties")
        .fetch_one(&pool)
        .await
        .expect("count");
    assert_eq!(stored, 0);
}
