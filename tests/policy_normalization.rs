mod support {
    pub mod http_post;
    pub mod http_response;
    pub mod migrated;
    pub mod postgres;
}

use ledger::http;
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, PgPool};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use support::http_post::post;
use support::migrated::{migrated_pool, migrated_postgres};
use tokio::net::TcpListener;

const SOURCE: &str = "github.com/example/governance";
const REF: &str = "refs/heads/main";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

fn document(version: &str) -> Value {
    json!({
        "kind": "please-behave/policy", "format": 2, "version": version,
        "classes": {
            "everyone": { "type": "all" },
            "production": {
                "type": "attribute", "name": "tier", "values": ["critical", "beta\r\none"]
            },
            "selected": {
                "type": "repositories",
                "repositories": ["github.com/example/zeta", "github.com/example/alpha"]
            }
        },
        "assignments": [
            {
                "rule_set": {
                    "source": "github.com/example/standards", "path": "sets/security",
                    "id": "security"
                },
                "classes": ["selected", "production"],
                "stages": [
                    { "date": "2027-01-01", "minimum_version": "1.10.1" },
                    { "date": "2026-03-01", "minimum_version": "1.9" }
                ]
            },
            {
                "rule_set": {
                    "source": "github.com/example/standards", "path": "sets/lint", "id": "lint"
                },
                "classes": ["everyone"],
                "stages": [{ "date": "2026-02-28", "minimum_version": "0.5.0" }]
            }
        ]
    })
}

fn sorted(value: &Value) -> Vec<String> {
    let mut items: Vec<String> = value
        .as_array()
        .expect("a list")
        .iter()
        .map(|item| item.as_str().expect("a text").to_string())
        .collect();
    items.sort();
    items
}

/// The rows of the registration as one comparable value, built without the code under test.
async fn stored_rows(pool: &PgPool, version: &str) -> Value {
    let key = "(source, path, ref, version_key) = ($1, $2, $3, $4::text[]::numeric[])";
    let key_version: Vec<String> = version.split('.').map(str::to_string).collect();
    let key_version = match key_version.len() {
        2 => vec![key_version[0].clone(), key_version[1].clone(), "0".into()],
        _ => key_version,
    };
    let mut classes = BTreeMap::new();
    let rows: Vec<(String, String, Option<String>)> = sqlx::query_as(AssertSqlSafe(format!(
        "select class_id, type, attribute_name from policy_classes where {key}"
    )))
    .bind(SOURCE)
    .bind(".")
    .bind(REF)
    .bind(&key_version)
    .fetch_all(pool)
    .await
    .expect("classes");
    for (id, kind, attribute) in rows {
        let values: Vec<String> = sqlx::query_scalar(AssertSqlSafe(format!(
            "select value from policy_class_values where {key} and class_id = $5
             order by value collate \"C\""
        )))
        .bind(SOURCE)
        .bind(".")
        .bind(REF)
        .bind(&key_version)
        .bind(&id)
        .fetch_all(pool)
        .await
        .expect("values");
        classes.insert(
            id,
            json!({ "type": kind, "attribute": attribute, "values": values }),
        );
    }
    let assignments: Vec<(i32, String, String, String)> = sqlx::query_as(AssertSqlSafe(format!(
        "select position, rule_set_source, rule_set_path, rule_set_id
         from policy_assignments where {key} order by position"
    )))
    .bind(SOURCE)
    .bind(".")
    .bind(REF)
    .bind(&key_version)
    .fetch_all(pool)
    .await
    .expect("assignments");
    let mut result = Vec::new();
    for (position, source, path, id) in assignments {
        let referenced: Vec<String> = sqlx::query_scalar(AssertSqlSafe(format!(
            "select class_id from policy_assignment_classes where {key} and position = $5
             order by class_id"
        )))
        .bind(SOURCE)
        .bind(".")
        .bind(REF)
        .bind(&key_version)
        .bind(position)
        .fetch_all(pool)
        .await
        .expect("assignment classes");
        let stages: Vec<(String, String)> = sqlx::query_as(AssertSqlSafe(format!(
            "select stage_date::text, minimum_version from policy_assignment_stages
             where {key} and position = $5 order by stage_date"
        )))
        .bind(SOURCE)
        .bind(".")
        .bind(REF)
        .bind(&key_version)
        .bind(position)
        .fetch_all(pool)
        .await
        .expect("stages");
        let stages: Vec<Value> = stages
            .into_iter()
            .map(|(date, minimum)| json!({ "date": date, "minimum_version": minimum }))
            .collect();
        result.push(json!({
            "rule_set": { "source": source, "path": path, "id": id },
            "classes": referenced, "stages": stages
        }));
    }
    json!({ "classes": classes, "assignments": result })
}

/// What the rows have to equal, derived from the document itself.
fn expected_rows(document: &Value) -> Value {
    let mut classes = BTreeMap::new();
    for (id, class) in document["classes"].as_object().expect("classes") {
        let (attribute, values) = match class["type"].as_str().expect("a type") {
            "all" => (Value::Null, json!([])),
            "attribute" => (class["name"].clone(), class["values"].clone()),
            _ => (Value::Null, class["repositories"].clone()),
        };
        let mut values = if values.is_array() {
            sorted(&values)
        } else {
            vec![]
        };
        values.sort_by(|left, right| left.as_bytes().cmp(right.as_bytes()));
        classes.insert(
            id.clone(),
            json!({ "type": class["type"], "attribute": attribute, "values": values }),
        );
    }
    let assignments: Vec<Value> = document["assignments"]
        .as_array()
        .expect("assignments")
        .iter()
        .map(|assignment| {
            let mut stages = assignment["stages"].as_array().expect("stages").clone();
            stages.sort_by(|left, right| left["date"].as_str().cmp(&right["date"].as_str()));
            json!({
                "rule_set": assignment["rule_set"],
                "classes": sorted(&assignment["classes"]),
                "stages": stages
            })
        })
        .collect();
    json!({ "classes": classes, "assignments": assignments })
}

async fn register(address: SocketAddr, version: &str, document: Value) -> String {
    let body = json!({
        "sender": SOURCE, "ref": REF,
        "policies": [{
            "source": SOURCE, "path": ".", "commit": COMMIT, "version": version,
            "document": document
        }]
    })
    .to_string();
    let (status, response) =
        tokio::task::spawn_blocking(move || post(address, "/v1/policy-registrations", &body))
            .await
            .expect("request finishes");
    assert_eq!(status, 200, "{response}");
    serde_json::from_str::<Value>(&response).expect("receipt")["outcomes"][0]["outcome"]
        .as_str()
        .expect("an outcome")
        .to_string()
}

async fn start(pool: PgPool) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(http::run(listener, pool));
    address
}

async fn row_count(pool: &PgPool) -> i64 {
    sqlx::query_scalar(
        "select (select count(*) from policy_classes) + (select count(*) from policy_class_values)
         + (select count(*) from policy_assignments)
         + (select count(*) from policy_assignment_classes)
         + (select count(*) from policy_assignment_stages)",
    )
    .fetch_one(pool)
    .await
    .expect("row count")
}

// @verifies REQ-0098: the rows match the document for every class kind and stay with the first registration.
#[tokio::test]
async fn a_created_registration_writes_rows_that_match_its_document() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start(pool.clone()).await;
    let first = document("2.7");

    assert_eq!(register(address, "2.7", first.clone()).await, "created");
    assert_eq!(stored_rows(&pool, "2.7").await, expected_rows(&first));

    let mut changed = first.clone();
    changed["assignments"] = json!([]);
    assert_eq!(register(address, "2.7.0", changed).await, "conflict");
    assert_eq!(register(address, "2.7", first.clone()).await, "unchanged");
    assert_eq!(stored_rows(&pool, "2.7").await, expected_rows(&first));
}

// @verifies REQ-0098: a registration without classes or assignments has no rows.
#[tokio::test]
async fn an_empty_registration_writes_no_rows() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start(pool.clone()).await;
    let empty = json!({
        "kind": "please-behave/policy", "format": 2, "version": "1.0",
        "classes": {}, "assignments": []
    });

    assert_eq!(register(address, "1.0", empty).await, "created");
    assert_eq!(row_count(&pool).await, 0);
}

// @verifies REQ-0098: each waiver is one row with its repository, Rule Set, reason and expiry.
#[tokio::test]
async fn a_created_registration_writes_a_row_per_waiver() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start(pool.clone()).await;
    let mut waived = document("2.7");
    waived["waivers"] = json!([
        {
            "repository": "github.com/example/zeta",
            "rule_set": { "source": "github.com/example/standards", "path": "sets", "id": "release" },
            "reason": "Replaced by example/omega.", "expires": "2027-03-31"
        },
        {
            "repository": "github.com/example/alpha",
            "rule_set": { "source": "github.com/example/standards", "path": "sets", "id": "base" },
            "reason": "Fork of a foreign project.", "expires": "2027-06-30"
        }
    ]);

    assert_eq!(register(address, "2.7", waived).await, "created");
    let rows: Vec<(String, String, String, String, String)> = sqlx::query_as(
        "select repository, rule_set_source || '/' || rule_set_path, rule_set_id, reason,
                expires::text
         from policy_waivers where (source, ref) = ($1, $2) order by repository",
    )
    .bind(SOURCE)
    .bind(REF)
    .fetch_all(&pool)
    .await
    .expect("waiver rows");
    assert_eq!(
        rows,
        [
            (
                "github.com/example/alpha".to_owned(),
                "github.com/example/standards/sets".to_owned(),
                "base".to_owned(),
                "Fork of a foreign project.".to_owned(),
                "2027-06-30".to_owned()
            ),
            (
                "github.com/example/zeta".to_owned(),
                "github.com/example/standards/sets".to_owned(),
                "release".to_owned(),
                "Replaced by example/omega.".to_owned(),
                "2027-03-31".to_owned()
            )
        ]
    );
}
