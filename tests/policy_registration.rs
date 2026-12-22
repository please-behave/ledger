mod support {
    pub mod http_get_as;
    pub mod http_post;
    pub mod http_response;
    pub mod migrated;
    pub mod platform_sync;
    pub mod postgres;
}

use ledger::{database, http};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::net::SocketAddr;
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use support::http_get_as::get_as;
use support::http_post::post;
use support::migrated::{migrated_pool, migrated_postgres};
use support::platform_sync::{access, inventory_entry, post_sync, sync_now, user};
use tokio::net::TcpListener;

const ROUTE: &str = "/v1/policy-registrations";
const SOURCE: &str = "github.com/example/governance";
const REF: &str = "refs/heads/main";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

#[derive(Deserialize)]
struct Vector {
    input: Value,
    digest: String,
}

fn vectors() -> Vec<Vector> {
    serde_json::from_str(include_str!(
        "../why/contracts/rule-digest/policy-vectors.json"
    ))
    .expect("policy digest vectors")
}

fn empty_document(version: &str) -> Value {
    json!({
        "kind": "please-behave/policy", "format": 2, "version": version,
        "classes": {}, "assignments": []
    })
}

fn entry(document: Value) -> Value {
    let mut entry = json!({ "source": SOURCE, "path": ".", "commit": COMMIT });
    if let Some(version) = document.get("version") {
        entry["version"] = version.clone();
    }
    entry["document"] = document;
    entry
}

fn batch(policies: Vec<Value>) -> Value {
    let mut batch = json!({ "sender": SOURCE, "ref": REF });
    batch["policies"] = Value::Array(policies);
    batch
}

async fn start(pool: PgPool) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(http::run(listener, pool));
    address
}

async fn submit_raw(address: SocketAddr, body: String) -> (u16, String) {
    tokio::task::spawn_blocking(move || post(address, ROUTE, &body))
        .await
        .expect("request finishes")
}

async fn submit(address: SocketAddr, body: Value) -> (u16, String) {
    submit_raw(address, body.to_string()).await
}

async fn outcomes(address: SocketAddr, body: Value) -> Vec<Value> {
    let (status, response) = submit(address, body).await;
    assert_eq!(status, 200, "{response}");
    serde_json::from_str::<Value>(&response).expect("registration receipt")["outcomes"]
        .as_array()
        .expect("outcomes")
        .clone()
}

async fn history(
    address: SocketAddr,
    route: String,
    viewer: Option<&'static str>,
) -> (u16, String) {
    tokio::task::spawn_blocking(move || {
        let header = [("x-viewer-id", viewer.unwrap_or_default())];
        get_as(
            address,
            &route,
            if viewer.is_some() { &header } else { &[] },
        )
    })
    .await
    .expect("read finishes")
}

fn source_query(path: &str, branch_ref: &str) -> String {
    let query = form_urlencoded::Serializer::new(String::new())
        .append_pair("source", SOURCE)
        .append_pair("path", path)
        .append_pair("ref", branch_ref)
        .finish();
    format!("{ROUTE}?{query}")
}

// @verifies REQ-0089: a registration equal to the current state, also with an equivalent version, stores nothing, and any other appends a state.
// @verifies REQ-0091: reordering leaves the digest unchanged, and a document without a version has its own digest.
#[tokio::test]
async fn registers_the_digest_vectors_in_request_order() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start(pool.clone()).await;
    let vectors = vectors();
    let mut entries: Vec<_> = vectors
        .iter()
        .map(|vector| entry(vector.input.clone()))
        .collect();
    entries[1]["commit"] = json!("a".repeat(64));
    let actual = outcomes(address, batch(entries)).await;
    let expected: Vec<_> = [
        "created",
        "unchanged",
        "created",
        "created",
        "created",
        "created",
        "created",
        "created",
    ]
    .into_iter()
    .zip(&vectors)
    .map(|(outcome, vector)| json!({ "outcome": outcome, "digest": vector.digest }))
    .collect();
    assert_eq!(actual, expected);

    let (sender, commit, document, digest): (String, String, Value, String) = sqlx::query_as(
        "select sender, commit_sha, document, digest from policy_states where version = $1
         order by id limit 1",
    )
    .bind("2.7")
    .fetch_one(&pool)
    .await
    .expect("the first payload remains");
    assert_eq!(sender, SOURCE);
    assert_eq!(commit, COMMIT);
    assert_eq!(document, vectors[0].input);
    assert_eq!(digest, vectors[0].digest);
}

// @verifies REQ-0089: concurrent retries of one state are applied one after another and store it once.
#[tokio::test]
async fn concurrent_equivalent_registrations_have_one_winner() {
    let postgres = migrated_postgres().await;
    let address = start(migrated_pool(&postgres).await).await;
    let first = batch(vec![entry(empty_document("1.2"))]);
    let second = batch(vec![entry(empty_document("1.2.0"))]);
    let (one, two) = tokio::join!(outcomes(address, first), outcomes(address, second));
    assert_eq!(one[0]["digest"], two[0]["digest"]);
    let mut kinds = [one[0]["outcome"].clone(), two[0]["outcome"].clone()];
    kinds.sort_by(|left, right| left.as_str().cmp(&right.as_str()));
    assert_eq!(kinds, [json!("created"), json!("unchanged")]);
}

async fn current_and_states(address: SocketAddr, route: String) -> (Value, Vec<Value>) {
    let (status, body) = history(address, route, Some("1")).await;
    assert_eq!(status, 200, "{body}");
    let result: Value = serde_json::from_str(&body).expect("policy history");
    let listed = result["registrations"]
        .as_array()
        .expect("registrations")
        .clone();
    (result["current"].clone(), listed)
}

fn registration_number(state: &Value) -> i64 {
    state["registration"]
        .as_str()
        .and_then(|id| id.parse().ok())
        .expect("a registration number")
}

async fn register_at(address: SocketAddr, document: Value, commit: &str) -> Value {
    let mut item = entry(document);
    item["commit"] = json!(commit);
    outcomes(address, batch(vec![item])).await[0]["outcome"].clone()
}

// @verifies REQ-0089: a new commit of the same content changes nothing, earlier content registered again is current again, and no version is needed.
// @verifies REQ-0092: the state registered last is listed first and named as current.
#[tokio::test]
async fn applies_the_state_registered_last() {
    let postgres = migrated_postgres().await;
    let address = start(migrated_pool(&postgres).await).await;
    let now = sync_now();
    post_sync(
        address,
        "example/*",
        now,
        &[inventory_entry(
            "governance",
            false,
            &access("all", now, &[user(1, "pull", false)]),
        )],
        &[],
    )
    .await;
    let mut first = empty_document("1.0");
    first.as_object_mut().expect("a document").remove("version");
    let mut second = first.clone();
    second["classes"]["everyone"] = json!({ "type": "all" });
    let (one, two, three) = ("1".repeat(40), "2".repeat(40), "3".repeat(40));

    assert_eq!(register_at(address, first.clone(), &one).await, "created");
    assert_eq!(register_at(address, first.clone(), &one).await, "unchanged");
    assert_eq!(register_at(address, first.clone(), &two).await, "unchanged");
    assert_eq!(register_at(address, second, &two).await, "created");
    assert_eq!(register_at(address, first, &three).await, "created");

    let (current, states) = current_and_states(address, source_query(".", REF)).await;
    assert_eq!(current, states[0]["registration"]);
    let listed: Vec<_> = states
        .iter()
        .map(|state| (state["commit"].clone(), state["version"].clone()))
        .collect();
    assert_eq!(
        listed,
        [&three, &two, &one].map(|commit| (json!(commit), Value::Null))
    );
    assert_eq!(states[0]["digest"], states[2]["digest"]);
}

// @verifies REQ-0089: concurrent registrations of one source are applied one after another, each against the state before it.
#[tokio::test]
async fn concurrent_registrations_of_a_source_are_both_applied() {
    let postgres = migrated_postgres().await;
    let address = start(migrated_pool(&postgres).await).await;
    let now = sync_now();
    post_sync(
        address,
        "example/*",
        now,
        &[inventory_entry(
            "governance",
            false,
            &access("all", now, &[user(1, "pull", false)]),
        )],
        &[],
    )
    .await;
    for round in 1..6 {
        let first = batch(vec![entry(empty_document(&format!("{round}.1")))]);
        let second = batch(vec![entry(empty_document(&format!("{round}.2")))]);
        let (one, two) = tokio::join!(outcomes(address, first), outcomes(address, second));
        assert_eq!(one[0]["outcome"], "created");
        assert_eq!(two[0]["outcome"], "created");
        let (current, states) = current_and_states(address, source_query(".", REF)).await;
        assert_eq!(states.len(), round * 2);
        assert_eq!(current, states[0]["registration"]);
        assert!(
            states
                .windows(2)
                .all(|pair| { registration_number(&pair[0]) > registration_number(&pair[1]) }),
            "{states:?}"
        );
    }
}

// @verifies REQ-0092: history scopes to the exact source and lists the latest state first whatever the versions.
// @verifies REQ-0078: the read requires an authenticated viewer ID.
// @verifies REQ-0080: a hidden repository's history matches an unknown source.
#[tokio::test]
async fn reads_the_history_of_visible_sources() {
    let postgres = migrated_postgres().await;
    let address = start(migrated_pool(&postgres).await).await;
    let now = sync_now();
    post_sync(
        address,
        "example/*",
        now,
        &[inventory_entry(
            "governance",
            false,
            &access("all", now, &[user(1, "pull", false)]),
        )],
        &[],
    )
    .await;

    let versions = ["10.2.1", "9.99", "10.1", "123456789012345678901.0"];
    let mut policies: Vec<_> = versions
        .iter()
        .map(|version| entry(empty_document(version)))
        .collect();
    let mut other_path = entry(empty_document("999.0"));
    other_path["path"] = json!("policies/platform");
    policies.push(other_path);
    let receipts = outcomes(address, batch(policies)).await;
    let mut other_branch = batch(vec![entry(empty_document("999.0"))]);
    other_branch["ref"] = json!("refs/heads/release/v1");
    outcomes(address, other_branch).await;

    let route = source_query(".", REF);
    let (status, body) = history(address, route.clone(), Some("1")).await;
    assert_eq!(status, 200, "{body}");
    let result: Value = serde_json::from_str(&body).expect("policy history");
    assert_eq!(
        result["current"],
        result["registrations"][0]["registration"]
    );
    let rows = result["registrations"].as_array().expect("registrations");
    assert_eq!(rows.len(), versions.len());
    for (row, index) in rows.iter().zip([3, 2, 1, 0]) {
        assert_eq!(row["version"], versions[index]);
        assert_eq!(row["commit"], COMMIT);
        assert_eq!(row["digest"], receipts[index]["digest"]);
        let date = row["registered_at"].as_str().expect("registered_at");
        assert!(date.ends_with('Z'));
        assert!(chrono::DateTime::parse_from_rfc3339(date).is_ok());
    }

    let hidden = history(address, route.clone(), Some("2")).await;
    let unknown = history(address, source_query("unknown", REF), Some("1")).await;
    assert_eq!(hidden, unknown);
    assert_eq!(hidden.0, 200);
    assert_eq!(
        serde_json::from_str::<Value>(&hidden.1).expect("empty history"),
        json!({ "current": null, "registrations": [] })
    );
    assert_eq!(history(address, route, None).await.0, 400);
    assert_eq!(
        history(address, source_query(".", "main"), Some("1"))
            .await
            .0,
        400
    );
}

fn detail_query(version: &str) -> String {
    let query = form_urlencoded::Serializer::new(String::new())
        .append_pair("source", SOURCE)
        .append_pair("path", ".")
        .append_pair("ref", REF)
        .append_pair("version", version)
        .finish();
    format!("{ROUTE}/detail?{query}")
}

fn detail_validator() -> jsonschema::Validator {
    let contracts = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("why/contracts");
    let load = |path: std::path::PathBuf| -> Value {
        serde_json::from_str(&std::fs::read_to_string(path).expect("a schema")).expect("JSON")
    };
    let mut registry = jsonschema::Registry::new();
    for api in ["read", "ingest"] {
        for file in std::fs::read_dir(contracts.join(api)).expect("the contracts") {
            let path = file.expect("an entry").path();
            let name = path.file_name().and_then(|n| n.to_str()).expect("a name");
            if name.ends_with(".schema.json") {
                registry = registry
                    .add(
                        format!("https://ledger.example/{api}/{name}"),
                        load(path.clone()),
                    )
                    .expect("a resource");
            }
        }
    }
    let registry = registry.prepare().expect("the registry");
    jsonschema::draft202012::options()
        .should_validate_formats(true)
        .with_base_uri("https://ledger.example/read/policy-registration.schema.json")
        .with_registry(&registry)
        .build(&load(
            contracts.join("read/policy-registration.schema.json"),
        ))
        .expect("the schema")
}

// @verifies REQ-0141: a state is returned whole as registered, with the case of its identities, and its registration or a numeric version names it.
// @verifies REQ-0078: the read requires an authenticated viewer ID.
// @verifies REQ-0080: a hidden repository's registration reads as unknown.
#[tokio::test]
async fn reads_one_registered_version_whole() {
    let postgres = migrated_postgres().await;
    let address = start(migrated_pool(&postgres).await).await;
    let now = sync_now();
    post_sync(
        address,
        "example/*",
        now,
        &[inventory_entry(
            "governance",
            false,
            &access("all", now, &[user(1, "pull", false)]),
        )],
        &[],
    )
    .await;
    let mut document = vectors()
        .into_iter()
        .find(|vector| {
            vector
                .input
                .get("waivers")
                .is_some_and(|w| w[0].is_object())
        })
        .expect("a vector with waivers")
        .input;
    document["version"] = json!("3.1");
    document["waivers"][0]["repository"] = json!("github.com/Example/Zeta");
    let receipts = outcomes(
        address,
        batch(vec![
            entry(document.clone()),
            entry(empty_document("4.0.0")),
        ]),
    )
    .await;

    let validator = detail_validator();
    let (status, body) = history(address, detail_query("3.1.0"), Some("1")).await;
    assert_eq!(status, 200, "{body}");
    let found: Value = serde_json::from_str(&body).expect("a version");
    assert!(validator.is_valid(&found), "{found}");
    assert_eq!(found["document"], document);
    assert_eq!(found["version"], "3.1");
    assert_eq!(
        found["document"]["waivers"][0]["repository"],
        "github.com/Example/Zeta"
    );
    assert_eq!(
        (
            &found["source"],
            &found["path"],
            &found["ref"],
            &found["commit"]
        ),
        (&json!(SOURCE), &json!("."), &json!(REF), &json!(COMMIT))
    );
    assert_eq!(found["digest"], receipts[0]["digest"]);
    assert_eq!(
        history(address, detail_query("3.1"), Some("1")).await.1,
        body
    );
    let registration = found["registration"].as_str().expect("a registration");
    let by_registration =
        detail_query("3.1").replace("version=3.1", &format!("registration={registration}"));
    assert_eq!(
        history(address, by_registration.clone(), Some("1")).await.1,
        body
    );
    let unregistered = detail_query("3.1").replace("version=3.1", "registration=999");
    assert_eq!(history(address, unregistered, Some("1")).await.0, 404);
    for route in [
        format!("{by_registration}&version=3.1"),
        detail_query("3.1").replace("version=3.1", "registration=0"),
        detail_query("3.1").replace("version=3.1", "registration=01"),
        detail_query("3.1").replace("version=3.1", "registration=x"),
    ] {
        assert_eq!(
            history(address, route.clone(), Some("1")).await.0,
            400,
            "{route}"
        );
    }

    let (status, body) = history(address, detail_query("4.0"), Some("1")).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).expect("a version")["version"],
        "4.0.0"
    );

    for version in ["3.2", "3", "3.1.1"] {
        let (status, _) = history(address, detail_query(version), Some("1")).await;
        assert_eq!(status, if version == "3" { 400 } else { 404 }, "{version}");
    }
    assert_eq!(
        history(address, detail_query("3.1"), Some("2")).await.0,
        404,
        "a source the viewer cannot see reads as unknown"
    );
    let unknown = detail_query("3.1").replace("governance", "unknown");
    assert_eq!(history(address, unknown, Some("2")).await.0, 404);
    assert_eq!(history(address, detail_query("3.1"), None).await.0, 400);
    let valid = detail_query("3.1");
    for route in [
        valid.replace("&version=3.1", ""),
        valid.replace("source=", "other="),
        format!("{valid}&version=4.0"),
        format!("{valid}&extra=1"),
        detail_query("03.1"),
        detail_query("3.1.0.0"),
        detail_query(""),
        valid.replace("refs%2Fheads%2Fmain", "main"),
    ] {
        assert_eq!(
            history(address, route.clone(), Some("1")).await.0,
            400,
            "{route}"
        );
    }
}

// @verifies REQ-0090: malformed envelopes and invalid documents leave no partial writes.
#[tokio::test]
async fn rejects_invalid_policy_batches_before_storage() {
    let pool = database::connect_lazily("postgres://unused@127.0.0.1:1/unused").expect("lazy pool");
    let address = start(pool).await;
    let sample = vectors().remove(0).input;
    let item = entry(sample);
    for (pointer, value) in invalid_fields() {
        let mut invalid = batch(vec![item.clone(), item.clone()]);
        *invalid.pointer_mut(pointer).expect(pointer) = value;
        let result = submit(address, invalid).await;
        assert_eq!(result.0, 400, "{pointer}: {result:?}");
    }

    let valid = batch(vec![item]).to_string();
    let duplicate = valid.replacen("\"format\":2", "\"format\":2,\"format\":2", 1);
    assert_ne!(valid, duplicate);
    assert_eq!(submit_raw(address, duplicate).await.0, 400);
    assert_eq!(
        submit_raw(address, " ".repeat(2 * 1024 * 1024 + 1)).await.0,
        413
    );
}

// @verifies REQ-0090: the entry and the document carry the same version or neither does.
#[tokio::test]
async fn rejects_a_version_that_only_one_of_entry_and_document_carries() {
    let pool = database::connect_lazily("postgres://unused@127.0.0.1:1/unused").expect("lazy pool");
    let address = start(pool).await;
    let item = entry(empty_document("1.0"));
    for pointer in ["", "/document"] {
        let mut invalid = item.clone();
        invalid
            .pointer_mut(pointer)
            .and_then(Value::as_object_mut)
            .expect(pointer)
            .remove("version");
        assert_eq!(
            submit(address, batch(vec![invalid])).await.0,
            400,
            "{pointer}"
        );
    }
}

// @verifies REQ-0090: registration validates attribute names against the storage bounds.
#[tokio::test]
async fn validates_policy_attribute_name_length() {
    let postgres = migrated_postgres().await;
    let address = start(migrated_pool(&postgres).await).await;
    for (length, status) in [(0, 400), (1, 200), (256, 200), (257, 400)] {
        let mut document = empty_document(&format!("1.{length}"));
        document["classes"]["selected"] = json!({
            "type": "attribute", "name": "é".repeat(length), "values": ["production"]
        });
        assert_eq!(
            submit(address, batch(vec![entry(document)])).await.0,
            status
        );
    }
}

// @verifies REQ-0090, REQ-0117: invalid, duplicate, also only in case, and unbounded waivers leave no partial writes.
#[tokio::test]
async fn rejects_invalid_waivers_before_storage() {
    let pool = database::connect_lazily("postgres://unused@127.0.0.1:1/unused").expect("lazy pool");
    let address = start(pool).await;
    let sample = vectors()
        .into_iter()
        .find(|vector| {
            vector
                .input
                .get("waivers")
                .is_some_and(|w| w[0].is_object())
        })
        .expect("a vector with waivers")
        .input;
    let item = entry(sample.clone());
    let mut duplicate = sample["waivers"][2].clone();
    duplicate["reason"] = json!("Another reason.");
    duplicate["expires"] = json!("2028-01-01");
    let mut case_duplicate = duplicate.clone();
    case_duplicate["repository"] = json!(
        sample["waivers"][2]["repository"]
            .as_str()
            .expect("a repository")
            .to_uppercase()
    );
    let mut with_classes = sample["waivers"][0].clone();
    with_classes["classes"] = json!(["everyone"]);
    for (pointer, value) in [
        ("/policies/1/document/waivers", json!({})),
        ("/policies/1/document/waivers/1", duplicate),
        ("/policies/1/document/waivers/1", case_duplicate),
        ("/policies/1/document/waivers/0/reason", json!("")),
        (
            "/policies/1/document/waivers/0/reason",
            json!("x".repeat(1025)),
        ),
        ("/policies/1/document/waivers/0/reason", json!("a\u{0}b")),
        (
            "/policies/1/document/waivers/0/expires",
            json!("2027-02-29"),
        ),
        (
            "/policies/1/document/waivers/0/expires",
            json!("2027-01-01T00:00:00Z"),
        ),
        (
            "/policies/1/document/waivers/0/repository",
            json!("github.com:443/example/zeta"),
        ),
        (
            "/policies/1/document/waivers/0/rule_set/id",
            json!("invalid/id"),
        ),
        (
            "/policies/1/document/waivers/0/rule_set/source",
            json!("github.com:443/example/standards"),
        ),
        ("/policies/1/document/waivers/0", with_classes),
        (
            "/policies/1/document/waivers/0",
            json!({"repository": "github.com/example/zeta"}),
        ),
    ] {
        let mut invalid = batch(vec![item.clone(), item.clone()]);
        *invalid.pointer_mut(pointer).expect(pointer) = value;
        let result = submit(address, invalid).await;
        assert_eq!(result.0, 400, "{pointer}: {result:?}");
    }
    let mut accepted = sample;
    accepted["waivers"][0]["reason"] = json!("x".repeat(1024));
    accepted["version"] = json!("3.1");
    let result = submit(address, batch(vec![entry(accepted)])).await;
    assert_ne!(result.0, 400, "{result:?}");
}

fn invalid_fields() -> Vec<(&'static str, Value)> {
    vec![
        ("/sender", json!("github.com/example/other")),
        ("/ref", json!("refs/tags/main")),
        ("/ref", json!("refs/heads/main.lock")),
        ("/ref", json!("refs/heads/a..b")),
        ("/ref", json!("refs/heads//main")),
        ("/ref", json!(format!("refs/heads/{}", "a".repeat(245)))),
        (
            "/policies/1/source",
            json!("github.com:443/example/governance"),
        ),
        ("/policies/1/path", json!("../policy")),
        ("/policies/1/commit", json!("12345678")),
        ("/policies/1/version", json!("02.7")),
        ("/policies/1/version", json!("2.8")),
        (
            "/policies/1/version",
            json!(format!("1.{}", "1".repeat(63))),
        ),
        ("/policies/1/document/kind", json!("please-behave/rule-set")),
        ("/policies/1/document/format", json!(1)),
        ("/policies/1/document/format", json!(2.0)),
        ("/policies/1/document/version", json!("2")),
        ("/policies/1/document/classes", json!([])),
        (
            "/policies/1/document/classes/everyone",
            json!({"type": "all", "values": ["x"]}),
        ),
        ("/policies/1/document/classes/production/values", json!([])),
        (
            "/policies/1/document/classes/production/values",
            json!(["x", "x"]),
        ),
        (
            "/policies/1/document/classes/selected/repositories",
            json!([]),
        ),
        (
            "/policies/1/document/classes/selected/repositories/0",
            json!("github.com:443/example/a"),
        ),
        (
            "/policies/1/document/assignments/0/rule_set/id",
            json!("invalid/id"),
        ),
        ("/policies/1/document/assignments/0/classes", json!([])),
        (
            "/policies/1/document/assignments/0/classes",
            json!(["selected", "selected"]),
        ),
        (
            "/policies/1/document/assignments/0/classes/0",
            json!("missing"),
        ),
        ("/policies/1/document/assignments/0/stages", json!([])),
        (
            "/policies/1/document/assignments/0/stages/0/date",
            json!("2026-03-01"),
        ),
        (
            "/policies/1/document/assignments/0/stages/0/date",
            json!("2027-02-29"),
        ),
        (
            "/policies/1/document/assignments/0/stages/0/date",
            json!("2027-01-01T00:00:00Z"),
        ),
        (
            "/policies/1/document/assignments/0/stages/0/minimum_version",
            json!("1.8"),
        ),
        (
            "/policies/1/document/assignments/0/stages/0/minimum_version",
            json!("1"),
        ),
        (
            "/policies/1/document/assignments/0/stages/0",
            json!({"date":"2027-01-01"}),
        ),
    ]
}

// @verifies REQ-0090: every default bound rejects an oversized collection.
#[tokio::test]
async fn enforces_default_policy_limits() {
    let pool = database::connect_lazily("postgres://unused@127.0.0.1:1/unused").expect("lazy pool");
    let address = start(pool).await;
    let document = vectors().remove(0).input;
    let template = entry(document.clone());
    assert_eq!(submit(address, batch(vec![template; 101])).await.0, 400);

    let mut classes = document.clone();
    for number in 0..98 {
        classes["classes"][format!("class-{number}")] = json!({ "type": "all" });
    }
    let mut assignments = document.clone();
    assignments["assignments"] = json!(vec![document["assignments"][1].clone(); 101]);
    let mut stages = document.clone();
    let distinct_stages: Vec<_> = (2500..2630)
        .map(|year| json!({"date": format!("{year}-01-01"), "minimum_version": "1.0"}))
        .collect();
    stages["assignments"][0]["stages"] = json!(distinct_stages);
    stages["assignments"][1]["stages"] = stages["assignments"][0]["stages"].clone();
    let mut waivers = document.clone();
    waivers["waivers"] = json!(
        (0..257)
            .map(|number| json!({
                "repository": format!("github.com/example/repo-{number}"),
                "rule_set": document["assignments"][0]["rule_set"], "reason": "Synthetic.",
                "expires": "2027-01-01"
            }))
            .collect::<Vec<_>>()
    );
    let mut repositories = document;
    repositories["classes"]["selected"]["repositories"] = json!(
        (0..257)
            .map(|number| format!("github.com/example/repo-{number}"))
            .collect::<Vec<_>>()
    );
    for rejected in [classes, assignments, stages, waivers, repositories] {
        assert_eq!(submit(address, batch(vec![entry(rejected)])).await.0, 400);
    }
}

struct RunningLedger(Child);

impl Drop for RunningLedger {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

// @verifies REQ-0090: environment settings replace the defaults in the running service.
#[tokio::test]
async fn uses_operator_policy_limit_overrides() {
    let postgres = migrated_postgres().await;
    migrated_pool(&postgres).await;
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("reserve port");
    let address = listener.local_addr().expect("address");
    drop(listener);
    let mut ledger = RunningLedger(
        Command::new(env!("CARGO_BIN_EXE_ledger"))
            .env("LEDGER_DATABASE_URL", &postgres.url)
            .env("LEDGER_LISTEN_ADDRESS", address.to_string())
            .env("LEDGER_POLICY_MAX_POLICIES", "1")
            .env("LEDGER_POLICY_MAX_CLASSES", "1")
            .env("LEDGER_POLICY_MAX_ASSIGNMENTS", "1")
            .env("LEDGER_POLICY_MAX_STAGES", "1")
            .env("LEDGER_POLICY_MAX_REPOSITORIES", "1")
            .env("LEDGER_POLICY_MAX_WAIVERS", "1")
            .stdout(Stdio::null())
            .spawn()
            .expect("start ledger with operator settings"),
    );
    for _ in 0..100 {
        if tokio::net::TcpStream::connect(address).await.is_ok() {
            break;
        }
        assert!(ledger.0.try_wait().expect("child status").is_none());
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let mut document = empty_document("1.0");
    document["classes"]["selected"] =
        json!({"type":"repositories","repositories":["github.com/example/governance"]});
    let mut assignment = vectors().remove(0).input["assignments"][0].clone();
    assignment["classes"] = json!(["selected"]);
    assignment["stages"]
        .as_array_mut()
        .expect("stages")
        .truncate(1);
    document["assignments"] = json!([assignment]);
    let allowed = batch(vec![entry(document.clone())]);
    assert_eq!(
        outcomes(address, allowed.clone()).await[0]["outcome"],
        "created"
    );

    let item = entry(document.clone());
    assert_eq!(
        submit(address, batch(vec![item.clone(), item])).await.0,
        400
    );
    let mut too_many_classes = document.clone();
    too_many_classes["classes"]["other"] = json!({"type":"all"});
    let mut too_many_assignments = document.clone();
    too_many_assignments["assignments"] = json!(vec![document["assignments"][0].clone(); 2]);
    let mut too_many_stages = document.clone();
    too_many_stages["assignments"][0]["stages"]
        .as_array_mut()
        .expect("stages")
        .push(json!({"date":"2027-02-01","minimum_version":"1.11"}));
    let waiver = |repository: &str| {
        json!({
            "repository": repository, "rule_set": document["assignments"][0]["rule_set"],
            "reason": "Synthetic.", "expires": "2027-01-01"
        })
    };
    let mut too_many_waivers = document.clone();
    too_many_waivers["waivers"] = json!([
        waiver("github.com/example/governance"),
        waiver("github.com/example/other")
    ]);
    document["classes"]["selected"]["repositories"] =
        json!(["github.com/example/governance", "github.com/example/other"]);
    for rejected in [
        too_many_classes,
        too_many_assignments,
        too_many_stages,
        too_many_waivers,
        document,
    ] {
        assert_eq!(submit(address, batch(vec![entry(rejected)])).await.0, 400);
    }
}
