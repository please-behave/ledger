mod support {
    pub mod envelope;
    pub mod http_get;
    pub mod http_get_as;
    pub mod http_post;
    pub mod http_response;
    pub mod migrated;
    pub mod open_repositories;
    pub mod postgres;
    pub mod registered_rules;
}

use ledger::{database, http};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, PgPool};
use std::net::SocketAddr;
use support::envelope::attestation_envelope as envelope;
use support::http_get::get;
use support::http_post::post;
use support::migrated::migrated_pool;
use support::open_repositories::open_repositories;
use support::postgres::postgres;
use support::registered_rules::seed_v2_check;
use tokio::net::TcpListener;

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const SET_SOURCE: &str = "github.com/example/sets";
const COMPLIANCE: &str =
    "/v1/rule-sets/compliance?source=github.com%2Fexample%2Fsets&path=.&id=baseline";
const COMPLETED: &str = "/v1/repositories/completed-rule-sets";
const NEWER: &str = "2026-12-02T00:00:00Z";
const OLDER: &str = "2026-12-01T00:00:00Z";

async fn start_service(pool: PgPool) -> SocketAddr {
    open_repositories(&pool).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(http::run(listener, pool));
    address
}

async fn post_json(address: SocketAddr, route: &'static str, body: Value) -> (u16, Value) {
    let (status, body) =
        tokio::task::spawn_blocking(move || post(address, route, &body.to_string()))
            .await
            .expect("the request finishes");
    (status, serde_json::from_str(&body).unwrap_or(Value::Null))
}

async fn read_json(address: SocketAddr, path: &'static str) -> Value {
    let (status, body) = tokio::task::spawn_blocking(move || get(address, path))
        .await
        .expect("the request finishes");
    assert_eq!(status, 200, "{body}");
    serde_json::from_str(&body).expect("a JSON body")
}

fn rule(index: usize) -> Value {
    json!({
        "source": "github.com/example/rules", "path": ".please/checks",
        "id": format!("member-{index}"), "version": "1.0", "kind": "check"
    })
}

async fn seed_rules(pool: &PgPool, count: usize) -> Vec<Value> {
    let mut members = Vec::new();
    for index in 0..count {
        let rule = rule(index);
        let digest = seed_v2_check(pool, &rule, COMMIT).await;
        members.push(json!({
            "source": rule["source"], "path": rule["path"], "id": rule["id"],
            "version": "1.0", "digest": digest, "enabled": true
        }));
    }
    members
}

async fn register_set(address: SocketAddr, members: &[Value], name: &str) -> (u16, Value) {
    let set = json!({
        "source": SET_SOURCE, "path": ".", "id": "baseline", "version": "1.0",
        "name": name, "definition": {}, "members": members
    });
    post_json(
        address,
        "/v1/rule-set-registrations",
        json!({"sender": "ci", "commit": COMMIT, "sets": [set]}),
    )
    .await
}

async fn attest(address: SocketAddr, repository: &str, statuses: &[&str]) -> String {
    let mut report = envelope(repository, &["check"], COMMIT, statuses);
    report["attestation"]["rule_sets"] = json!([{
        "source": SET_SOURCE, "path": ".", "id": "baseline", "version": "1.0",
        "execution_points": ["check"]
    }]);
    for (index, result) in report["attestation"]["results"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .enumerate()
    {
        let rule = rule(index);
        result["rule"] = json!({"source": rule["source"], "path": rule["path"], "id": rule["id"]});
    }
    let (status, body) = post_json(address, "/v1/attestations", report).await;
    assert_eq!(status, 201, "{body}");
    body["id"].as_str().expect("the id").to_string()
}

async fn received_from(pool: &PgPool, time: &str) {
    sqlx::query(AssertSqlSafe(format!(
        "alter table attestations alter column received_at set default '{time}'::timestamptz"
    )))
    .execute(pool)
    .await
    .expect("set the receipt time");
}

async fn kept_rows(pool: &PgPool) -> Vec<Value> {
    sqlx::query_scalar(
        "select to_jsonb(c) from repository_current_rule_set_completeness c
         order by repository, rule_set_id, version",
    )
    .fetch_all(pool)
    .await
    .expect("read the kept completeness")
}

fn entry(repository: &str, registered: bool, complete: bool, members: &Value) -> Value {
    json!({"repository": repository, "version": "1.0", "registered": registered,
           "complete": complete, "non_passing_members": members})
}

// @verifies REQ-0107: a Rule Set registered after the attestation that binds it changes the kept rows from unregistered to its completeness, and a conflicting registration changes nothing.
#[tokio::test(flavor = "multi_thread")]
async fn registering_a_set_completes_the_rows_that_bound_it_unregistered() {
    let postgres = postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let members = seed_rules(&pool, 2).await;
    attest(address, "github.com/o/passing", &["PASS", "PASS"]).await;
    attest(address, "github.com/o/failing", &["PASS", "FAIL"]).await;
    let unregistered = |repository| entry(repository, false, false, &json!([]));
    assert_eq!(
        read_json(address, COMPLIANCE).await,
        json!([
            unregistered("github.com/o/failing"),
            unregistered("github.com/o/passing")
        ])
    );
    assert_eq!(read_json(address, COMPLETED).await, json!([]));

    let (status, receipt) = register_set(address, &members, "Baseline").await;
    assert_eq!(status, 200, "{receipt}");

    let failure = json!({"source": members[1]["source"], "path": members[1]["path"],
                         "id": members[1]["id"], "version": "1.0", "status": "FAIL"});
    assert_eq!(
        read_json(address, COMPLIANCE).await,
        json!([
            entry("github.com/o/failing", true, false, &json!([failure])),
            entry("github.com/o/passing", true, true, &json!([]))
        ])
    );
    assert_eq!(
        read_json(address, COMPLETED).await,
        json!([{"repository": "github.com/o/passing", "sets": [
            {"source": SET_SOURCE, "path": ".", "id": "baseline", "version": "1.0", "name": "Baseline"}
        ]}])
    );

    sqlx::query("update repository_current_rule_set_completeness set registered = false, complete = false, non_passing_members = '[]'")
        .execute(&pool)
        .await
        .expect("make the rows stale");
    let (status, receipt) = register_set(address, &members, "Another name").await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["outcomes"][0]["outcome"], "conflict", "{receipt}");
    assert!(
        kept_rows(&pool)
            .await
            .iter()
            .all(|row| row["registered"] == false)
    );
}

// @verifies REQ-0107: an attestation that is not the newest check attestation of its repository leaves the kept rows as they are, whatever the order in which they arrive.
#[tokio::test(flavor = "multi_thread")]
async fn an_older_attestation_arriving_later_does_not_replace_the_kept_rows() {
    let postgres = postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let members = seed_rules(&pool, 2).await;
    register_set(address, &members, "Baseline").await;
    let repository = "github.com/o/name";

    received_from(&pool, NEWER).await;
    let newest = attest(address, repository, &["PASS", "PASS"]).await;
    received_from(&pool, OLDER).await;
    attest(address, repository, &["PASS", "FAIL"]).await;

    assert_eq!(
        read_json(address, COMPLIANCE).await,
        json!([entry(repository, true, true, &json!([]))])
    );
    let rows = kept_rows(&pool).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["attestation_id"], newest);

    received_from(&pool, "2026-12-03T00:00:00Z").await;
    let failing = attest(address, repository, &["FAIL", "PASS"]).await;
    let rows = kept_rows(&pool).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["attestation_id"], failing);
    assert_eq!(rows[0]["complete"], false);
    assert_eq!(rows[0]["non_passing_members"][0]["status"], "FAIL");
    assert_eq!(read_json(address, COMPLETED).await, json!([]));
}

// @verifies REQ-0107: the backfill writes the rows of the newest check attestations from the history, can run again and replaces nothing that is current.
#[tokio::test(flavor = "multi_thread")]
async fn the_backfill_reproduces_the_kept_rows_and_runs_again() {
    let postgres = postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let members = seed_rules(&pool, 2).await;
    attest(address, "github.com/o/early", &["PASS", "PASS"]).await;
    register_set(address, &members, "Baseline").await;
    attest(address, "github.com/o/complete", &["PASS", "PASS"]).await;
    attest(address, "github.com/o/incomplete", &["PASS", "NOT_RUN"]).await;
    let before = kept_rows(&pool).await;
    let answers = (
        read_json(address, COMPLIANCE).await,
        read_json(address, COMPLETED).await,
    );
    assert_eq!(before.len(), 3);
    sqlx::query("truncate repository_current_rule_set_completeness")
        .execute(&pool)
        .await
        .expect("clear the kept rows");

    assert_eq!(
        database::backfill_current_rule_set_completeness(&pool)
            .await
            .expect("backfill"),
        3
    );

    assert_eq!(kept_rows(&pool).await, before);
    assert_eq!(
        (
            read_json(address, COMPLIANCE).await,
            read_json(address, COMPLETED).await
        ),
        answers
    );
    sqlx::query("update repository_current_rule_set_completeness set complete = false")
        .execute(&pool)
        .await
        .expect("mark the kept rows");
    database::backfill_current_rule_set_completeness(&pool)
        .await
        .expect("again");
    assert!(
        kept_rows(&pool)
            .await
            .iter()
            .all(|row| row["complete"] == false)
    );
}
