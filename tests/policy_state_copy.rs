mod support {
    pub mod http_get_as;
    pub mod http_post;
    pub mod http_response;
    pub mod migrated;
    pub mod platform_sync;
    pub mod postgres;
}

use chrono::{NaiveDate, TimeDelta, Utc};
use ledger::http;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::net::SocketAddr;
use std::process::Command;
use support::http_get_as::get_as;
use support::migrated::{migrated_pool, migrated_postgres};
use support::platform_sync::{access, inventory_entry, post_sync, sync_now, user};
use tokio::net::TcpListener;

const SOURCE: &str = "github.com/acme/governance";
const POLICY_QUERY: &str = "source=github.com/acme/governance&path=.&ref=refs/heads/main";

fn day(offset: i64) -> NaiveDate {
    Utc::now().date_naive() + TimeDelta::days(offset)
}

/// Stores a registration as the release before stored it.
async fn registered(pool: &PgPool, version: &str, days_ago: i32) {
    sqlx::query(
        "insert into policy_registrations
         (source, path, ref, version, commit_sha, document, digest, sender, registered_at)
         values ($1, '.', 'refs/heads/main', $2, repeat('a', 40), $3, 'digest-' || $2, $1,
                 now() - make_interval(days => $4))",
    )
    .bind(SOURCE)
    .bind(version)
    .bind(json!({
        "kind": "please-behave/policy", "format": 2, "version": version,
        "classes": { "everyone": { "type": "all" } },
        "assignments": [{
            "rule_set": { "source": "github.com/acme/rules", "path": "sets", "id": "base" },
            "classes": ["everyone"],
            "stages": [{ "date": "2026-01-01", "minimum_version": version }]
        }]
    }))
    .bind(days_ago)
    .execute(pool)
    .await
    .expect("store the registration");
}

fn migrate(url: &str) {
    let status = Command::new(env!("CARGO_BIN_EXE_ledger"))
        .arg("migrate")
        .env("LEDGER_DATABASE_URL", url)
        .status()
        .expect("run ledger migrate");
    assert!(status.success(), "{status}");
}

async fn states(pool: &PgPool) -> Vec<(i64, String, bool, i64, i64)> {
    sqlx::query_as(
        "select p.id, p.version, p.became_current,
                (select count(*) from policy_state_classes where state_id = p.id),
                (select count(*) from policy_state_assignment_stages where state_id = p.id)
         from policy_states as p order by p.id",
    )
    .fetch_all(pool)
    .await
    .expect("the states")
}

async fn read(address: SocketAddr, path: String) -> Value {
    let (status, body) =
        tokio::task::spawn_blocking(move || get_as(address, &path, &[("X-Viewer-Id", "1")]))
            .await
            .expect("the read finishes");
    assert_eq!(status, 200, "{body}");
    serde_json::from_str(&body).expect("a JSON body")
}

// @verifies REQ-0154: the copy keeps every registration with its time, marks the one that never became current, changes nothing the second time, and past days read as before.
#[tokio::test]
async fn copies_the_stored_registrations_once() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    registered(&pool, "1.0", 10).await;
    registered(&pool, "2.0", 5).await;
    registered(&pool, "1.5", 3).await;

    migrate(&database.url);
    let copied = states(&pool).await;
    assert_eq!(
        copied
            .iter()
            .map(|state| (state.1.as_str(), state.2, state.3, state.4))
            .collect::<Vec<_>>(),
        [
            ("1.0", true, 1, 1),
            ("2.0", true, 1, 1),
            ("1.5", false, 1, 1)
        ]
    );
    migrate(&database.url);
    assert_eq!(states(&pool).await, copied);

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(http::run(listener, pool.clone()));
    let now = sync_now();
    post_sync(
        address,
        "acme/*",
        now,
        &[inventory_entry(
            "governance",
            false,
            &access("all", now, &[user(1, "pull", false)]),
        )],
        &[],
    )
    .await;
    sqlx::query(
        "insert into policy_binding_events
             (platform, host, owner, source, path, ref, event, actor_id, actor_name, occurred_at)
         values ('github', 'github.com', 'acme', $1, '.', 'refs/heads/main', 'bound', 5, 'Ada',
                 now() - interval '20 days')",
    )
    .bind(SOURCE)
    .execute(&pool)
    .await
    .expect("bind the policy");

    for (offset, version) in [(-7, "1.0"), (-4, "2.0"), (-1, "2.0"), (0, "2.0")] {
        let path = format!(
            "/v1/policy-bindings/as-of?platform=github&host=github.com&owner=acme&date={}",
            day(offset)
        );
        let as_of = read(address, path).await;
        assert_eq!(as_of["policies"][0]["version"], version, "day {offset}");
    }
    let history = read(address, format!("/v1/policy-registrations?{POLICY_QUERY}")).await;
    let listed: Vec<_> = history["registrations"]
        .as_array()
        .expect("states")
        .iter()
        .map(|state| state["version"].clone())
        .collect();
    assert_eq!(listed, ["1.5", "2.0", "1.0"]);
    assert_eq!(
        history["current"],
        history["registrations"][1]["registration"]
    );
}
