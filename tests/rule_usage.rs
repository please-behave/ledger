mod support {
    pub mod envelope;
    pub mod http_get_as;
    pub mod http_post;
    pub mod http_response;
    pub mod migrated;
    pub mod platform_sync;
    pub mod postgres;
    pub mod registered_rules;
}

use chrono::TimeDelta;
use ledger::http;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::net::SocketAddr;
use support::envelope::attestation_with_results;
use support::http_get_as::get_as;
use support::http_post::post;
use support::migrated::{TestDatabase, migrated_pool, migrated_postgres};
use support::platform_sync::{access, inventory_entry, post_sync, sync_now, user};
use support::registered_rules::seed_v2_check;

const RULES: &str = "github.com/standards/rules";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const VIEWER: i64 = 1;
const STRANGER: i64 = 2;

struct World {
    address: SocketAddr,
    first: String,
    second: String,
    _database: TestDatabase,
}

fn rule(version: &str) -> Value {
    json!({ "source": RULES, "path": "checks", "id": "lint", "version": version, "kind": "check" })
}

impl World {
    /// The rule `lint` in the registered versions 1.0 and 2.0, and the repositories of acme, of
    /// which the viewer sees all but `hidden`.
    async fn start(repositories: &[&str]) -> Self {
        let database = migrated_postgres().await;
        let pool: PgPool = migrated_pool(&database).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = listener.local_addr().expect("address");
        tokio::spawn(http::run(listener, pool.clone()));
        let first = seed_v2_check(&pool, &rule("1.0"), COMMIT).await;
        let second = seed_v2_check(&pool, &rule("2.0"), COMMIT).await;
        let completed_at = sync_now() - TimeDelta::hours(1);
        let entries: Vec<Value> = repositories
            .iter()
            .map(|name| {
                let viewer = if *name == "hidden" { STRANGER } else { VIEWER };
                let users = [user(viewer, "pull", false)];
                let read = access("all", completed_at, &users);
                inventory_entry(name, *name == "archived", &read)
            })
            .collect();
        post_sync(address, "acme/*", completed_at, &entries, &[]).await;
        Self {
            address,
            first,
            second,
            _database: database,
        }
    }

    async fn attest(&self, repository: &str, point: &str, results: &[Value]) {
        let body = attestation_with_results(
            &format!("github.com/acme/{repository}"),
            &[point],
            COMMIT,
            results,
        )
        .to_string();
        let address = self.address;
        let (status, body) =
            tokio::task::spawn_blocking(move || post(address, "/v1/attestations", &body))
                .await
                .expect("write completes");
        assert_eq!(status, 201, "{body}");
    }

    async fn read(&self, query: &str) -> (u16, Value) {
        let address = self.address;
        let path = format!("/v1/rules/usage?{query}");
        let (status, body) =
            tokio::task::spawn_blocking(move || get_as(address, &path, &[("X-Viewer-Id", "1")]))
                .await
                .expect("read completes");
        let body: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        if status == 200 {
            let schema: Value =
                serde_json::from_str(include_str!("../why/contracts/read/rule-usage.schema.json"))
                    .expect("the schema");
            let validator = jsonschema::validator_for(&schema).expect("a valid schema");
            assert!(validator.is_valid(&body), "{body}");
        }
        (status, body)
    }

    async fn usage(&self, rest: &str) -> Value {
        let (status, body) = self.read(&lint(rest)).await;
        assert_eq!(status, 200, "{body}");
        body
    }
}

/// A result of `lint` in the version with the digest; `index` tells the results of one run apart.
fn result(index: usize, status: &str, version: &str, digest: &str) -> Value {
    json!({
        "id": format!("rule-{index}"), "kind": "check", "status": status,
        "rule": {
            "source": RULES, "path": "checks", "id": "lint", "version": version, "digest": digest
        }
    })
}

fn lint(rest: &str) -> String {
    format!("rule_source={RULES}&rule_path=checks&rule_id=lint{rest}")
}

/// The repository, version and status of each entry, in order.
fn listed(body: &Value) -> Vec<(&str, &str, &str)> {
    body["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .map(|entry| {
            let text = |field: &str| entry[field].as_str().expect("a text");
            (
                text("repository")
                    .rsplit('/')
                    .next()
                    .expect("a repository name"),
                text("version"),
                text("status"),
            )
        })
        .collect()
}

// @verifies REQ-0170: the newest check of each visible repository that is not archived states the
// versions it runs, once each with the worst status, ordered by version and repository; an older
// check, a hook run, a hidden and an archived repository count nowhere. Each states since when the
// repository runs the rule and the version.
#[tokio::test]
async fn the_read_states_the_versions_of_the_newest_checks() {
    let world = World::start(&["alpha", "beta", "moved", "hidden", "archived"]).await;
    let one = |index, status| result(index, status, "1.0", &world.first);
    let two = |index, status| result(index, status, "2.0", &world.second);
    world.attest("moved", "check", &[one(0, "PASS")]).await;
    world.attest("moved", "check", &[two(0, "PASS")]).await;
    world.attest("moved", "pre-commit", &[one(0, "PASS")]).await;
    let repeated = [
        one(0, "PASS"),
        one(1, "FAIL"),
        one(2, "WARN"),
        two(3, "PASS"),
    ];
    world.attest("beta", "check", &repeated).await;
    let altered = result(0, "PASS", "1.0", "v2:sha256:altered");
    world.attest("alpha", "check", &[altered]).await;
    for repository in ["hidden", "archived"] {
        world.attest(repository, "check", &[one(0, "PASS")]).await;
    }

    let body = world.usage("").await;
    assert_eq!(
        listed(&body),
        [
            ("alpha", "1.0", "PASS"),
            ("beta", "1.0", "FAIL"),
            ("beta", "2.0", "PASS"),
            ("moved", "2.0", "PASS"),
        ]
    );
    assert_eq!(body["total"], 4);
    assert_eq!(
        body["versions"],
        json!([
            { "version": "1.0", "repositories": 2 },
            { "version": "2.0", "repositories": 2 }
        ])
    );
    assert_eq!(
        body["entries"][0]["verification"],
        json!({ "status": "unverified", "reason": "mismatch" })
    );
    assert_eq!(
        body["entries"][1]["verification"],
        json!({ "status": "verified" })
    );

    let time = |entry: usize, field: &str| {
        let time = body["entries"][entry][field].as_str().expect("a time");
        chrono::DateTime::parse_from_rfc3339(time).expect("an RFC 3339 time")
    };
    assert!(
        time(3, "first_run_at") < time(3, "version_first_run_at"),
        "moved ran 1.0 before 2.0"
    );
    assert_eq!(time(3, "version_first_run_at"), time(3, "received_at"));
    assert_eq!(time(1, "first_run_at"), time(1, "version_first_run_at"));

    let one_version = world.usage("&rule_version=2.0.0").await;
    assert_eq!(
        listed(&one_version),
        [("beta", "2.0", "PASS"), ("moved", "2.0", "PASS")]
    );
    let (status, unknown) = world
        .read(&format!(
            "rule_source={RULES}&rule_path=checks&rule_id=none"
        ))
        .await;
    assert_eq!(status, 200);
    assert_eq!(
        unknown,
        json!({ "total": 0, "versions": [], "entries": [] })
    );
    for query in [
        "rule_path=checks&rule_id=lint".to_owned(),
        lint("&rule_version=2"),
        lint("&rule_id=lint"),
        lint("&from=2026-01-01"),
    ] {
        assert_eq!(world.read(&query).await.0, 400, "{query}");
    }
}

// @verifies REQ-0170: at most 500 entries are listed, and the total and the repositories per
// version count all of them.
#[tokio::test]
async fn the_read_lists_the_first_500_entries_and_counts_all() {
    let names: Vec<String> = (0..51).map(|number| format!("repo-{number:02}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let world = World::start(&names).await;
    let results: Vec<Value> = (0..10)
        .map(|minor| result(minor, "PASS", &format!("3.{minor}"), "v2:sha256:none"))
        .collect();
    for name in &names {
        world.attest(name, "check", &results).await;
    }

    let body = world.usage("").await;
    assert_eq!(body["total"], 510);
    assert_eq!(body["entries"].as_array().expect("entries").len(), 500);
    assert_eq!(body["entries"][0]["version"], "3.0");
    assert_eq!(body["entries"][499]["version"], "3.9");
    assert_eq!(
        body["versions"].as_array().expect("versions").len(),
        10,
        "{body}"
    );
    assert_eq!(
        body["versions"][9],
        json!({ "version": "3.9", "repositories": 51 })
    );
}
