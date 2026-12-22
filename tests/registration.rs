mod support {
    pub mod http_get;
    pub mod http_get_as;
    pub mod http_post;
    pub mod http_response;
    pub mod legacy_rules;
    pub mod migrated;
    pub mod postgres;
    pub mod registered_rules;
}

use ledger::http;
use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::fmt::Write;
use std::net::SocketAddr;
use support::http_get::get;
use support::http_post::post;
use support::legacy_rules::seed_v1_check;
use support::migrated::{migrated_pool, migrated_postgres};
use support::registered_rules::{check_digest, seed_v2_check};
use tokio::net::TcpListener;

const ROUTE: &str = "/v1/rule-registrations";
const RULE_SET_ROUTE: &str = "/v1/rule-set-registrations";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const RETRY_COMMIT: &str = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";

#[derive(Deserialize)]
struct Vector {
    input: Box<RawValue>,
    digest: String,
}

fn vectors() -> Vec<Vector> {
    serde_json::from_str(include_str!("../why/contracts/rule-digest/vectors-v2.json")).unwrap()
}

fn legacy_vector() -> Vector {
    serde_json::from_str::<Vec<Vector>>(include_str!("../why/contracts/rule-digest/vectors.json"))
        .unwrap()
        .remove(0)
}

async fn start_service(pool: PgPool) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(http::run(listener, pool));
    address
}

async fn submit(address: SocketAddr, body: String) -> (u16, String) {
    submit_to(address, ROUTE, body).await
}

async fn submit_to(address: SocketAddr, route: &'static str, body: String) -> (u16, String) {
    tokio::task::spawn_blocking(move || post(address, route, &body))
        .await
        .expect("request finishes")
}

async fn outcomes(address: SocketAddr, body: String) -> Value {
    registration_outcomes(address, ROUTE, body).await
}

async fn registration_outcomes(address: SocketAddr, route: &'static str, body: String) -> Value {
    let (status, receipt) = submit_to(address, route, body).await;
    assert_eq!(status, 200, "{receipt}");
    serde_json::from_str::<Value>(&receipt).expect("JSON receipt")["outcomes"].clone()
}

async fn read_registry(address: SocketAddr, path: &str) -> (u16, String) {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || get(address, &path))
        .await
        .expect("request finishes")
}

fn rule_cursor(summary: &Value) -> Value {
    json!({
        "source": summary["source"],
        "path": summary["path"],
        "id": summary["id"],
        "version": summary["version"],
        "scan": summary["scan"],
    })
}

fn rules_after(cursor: &Value, limit: usize) -> String {
    registry_after("/v1/rules", cursor, limit)
}

fn registry_after(route: &str, cursor: &Value, limit: usize) -> String {
    let encoded: String = cursor
        .to_string()
        .bytes()
        .fold(String::new(), |mut encoded, byte| {
            write!(encoded, "%{byte:02X}").unwrap();
            encoded
        });
    let separator = if route.contains('?') { '&' } else { '?' };
    format!("{route}{separator}limit={limit}&before={encoded}")
}

async fn rules_page(address: SocketAddr, path: &str) -> Vec<Value> {
    let (status, body) = read_registry(address, path).await;
    assert_eq!(status, 200, "{body}");
    serde_json::from_str(&body).unwrap()
}

// @verifies REQ-0029, REQ-0030
#[tokio::test(flavor = "multi_thread")]
async fn registry_pages_summaries_and_reads_all_versions() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;
    let source = "github.com/team/rules";
    let path = "checks/quality & style+";
    let id = "summary";
    let older_owner = "github.com/team/Rule-Registry";
    let greatest_owner = "  Release Key  ";
    let huge_version = "99999999999999999999999999999999999999999999999999999999999999.0";
    let review = json!({
        "source": source, "path": path, "id": id, "version": huge_version,
        "kind": "review", "name": "<b>Summary</b>", "description": "  One & two\n",
        "definition": {}, "files": {},
        "blocking": false, "prompt": " Keep <script> & \"quotes\".\r\n",
        "knowledge": {"extra": ["<img src=x>", {"kept": true}], "text": "  line\r\n"},
    });
    let older: Vec<_> = ["2.10", "10.0", "2.2"]
        .into_iter()
        .map(|version| {
            json!({
                "source": source, "path": path, "id": id, "version": version, "kind": "check",
                "definition": {}, "files": {},
            })
        })
        .collect();
    let greatest_receipt = outcomes(
        address,
        json!({"sender": greatest_owner, "commit": COMMIT, "rules": [
            review,
            {"source": source, "path": path, "id": "other", "version": "1.0", "kind": "check",
             "definition": {}, "files": {}},
            {"source": source, "path": "checks/other", "id": id, "version": "1.0", "kind": "check",
             "definition": {}, "files": {}},
            {"source": "a.test/team/rules", "path": path, "id": id, "version": "1.0", "kind": "check",
             "definition": {}, "files": {}},
        ]}).to_string(),
    )
    .await;
    assert_eq!(greatest_receipt[0]["outcome"], "created");
    let older_receipt = outcomes(
        address,
        json!({"sender": older_owner, "commit": COMMIT, "rules": older}).to_string(),
    )
    .await;
    let retry = outcomes(
        address,
        json!({"sender": "another-ci", "commit": RETRY_COMMIT, "rules": [review]}).to_string(),
    )
    .await;
    assert_eq!(retry[0]["outcome"], "unchanged");
    assert_eq!(retry[0]["digest"], greatest_receipt[0]["digest"]);

    let first_page = rules_page(address, "/v1/rules?limit=1").await;
    let scan = &first_page[0]["scan"];
    assert_eq!(scan["registrations"], 7);
    assert_eq!(
        first_page,
        vec![json!({
            "source": source, "path": path, "id": id, "version": huge_version,
            "kind": "review", "name": review["name"], "description": review["description"],
            "owner": greatest_owner, "scan": scan, "rule_sets": [], "archived": false,
        })]
    );

    let next_page = rules_page(address, &rules_after(&rule_cursor(&first_page[0]), 200)).await;
    assert_eq!(
        next_page,
        vec![
            json!({"source": source, "path": path, "id": "other", "version": "1.0",
                "kind": "check", "owner": greatest_owner, "scan": scan, "rule_sets": [],
                "archived": false}),
            json!({"source": "a.test/team/rules", "path": path, "id": id, "version": "1.0",
                "kind": "check", "owner": greatest_owner, "scan": scan, "rule_sets": [],
                "archived": false}),
            json!({"source": source, "path": "checks/other", "id": id, "version": "1.0",
                "kind": "check", "owner": greatest_owner, "scan": scan, "rule_sets": [],
                "archived": false}),
        ]
    );

    let (status, body) = read_registry(
        address, "/v1/rules/detail?source=github.com%2Fteam%2Frules&path=checks%2Fquality+%26+style%2B&id=summary",
    )
    .await;
    assert_eq!(status, 200);
    let versions: Vec<Value> = serde_json::from_str(&body).unwrap();
    assert_eq!(versions.len(), 4);
    let read_fields = |mut rule: Value| {
        let fields = rule.as_object_mut().unwrap();
        fields.entry("shared_files").or_insert(json!({}));
        fields.insert("results".into(), json!([]));
        rule
    };
    for (version, index) in versions.iter().zip([2, 0, 1]) {
        let mut expected = read_fields(older[index].clone());
        expected["owner"] = json!(older_owner);
        expected["rule_sets"] = json!([]);
        expected["digest"] = older_receipt[index]["digest"].clone();
        expected["commit"] = json!(COMMIT);
        expected["registered_at"] = version["registered_at"].clone();
        assert_eq!(*version, expected);
        assert!(version["registered_at"].as_str().unwrap().ends_with('Z'));
    }
    let mut expected_review = read_fields(review);
    expected_review["owner"] = json!(greatest_owner);
    expected_review["rule_sets"] = json!([]);
    expected_review["digest"] = greatest_receipt[0]["digest"].clone();
    expected_review["commit"] = json!(COMMIT);
    expected_review["registered_at"] =
        json!(sqlx::query_scalar::<_, String>(
        "select to_char(registered_at at time zone 'utc', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') \
         from rule_registrations where source = $1 and path = $2 and id = $3 and version = $4",
    )
    .bind(source)
    .bind(path)
    .bind(id)
    .bind(huge_version)
    .fetch_one(&pool)
    .await
    .unwrap());
    assert_eq!(versions[3], expected_review);

    let (status, body) = read_registry(
        address,
        "/v1/rules/detail?source=github.com%2Fteam%2Frules&path=checks%2Fother&id=summary",
    )
    .await;
    assert_eq!(status, 200);
    let only_version: Vec<Value> = serde_json::from_str(&body).unwrap();
    assert_eq!(only_version.len(), 1);
    assert_eq!(only_version[0]["owner"], greatest_owner);
}

// @verifies REQ-0029
#[tokio::test(flavor = "multi_thread")]
async fn registry_orders_names_across_pages_even_after_new_registrations() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;
    let expected = [
        ("b.test", "checks", "empty", Some("")),
        ("a.test", "checks", "second", Some("ALPHA")),
        ("b.test", "a", "third", Some("alpha")),
        ("b.test", "checks", "fifth", Some("ALPHA")),
        ("b.test", "checks", "fourth", Some("Alpha")),
        ("b.test", "checks", "Banana", None),
        ("b.test", "checks", "last-ascii", Some("zeta")),
        ("b.test", "checks", "accent-first", Some("éclair")),
        ("b.test", "checks", "accent-second", Some("Éclair")),
        ("b.test", "checks", "greek", Some("Ωmega")),
    ];
    let rules: Vec<_> = expected
        .iter()
        .rev()
        .map(|(source, path, id, name)| {
            let mut rule = json!({"source": source, "path": path, "id": id,
                "version": "1.0", "kind": "check", "definition": {}, "files": {}});
            if let Some(name) = name {
                rule["name"] = json!(name);
            }
            rule
        })
        .collect();
    outcomes(
        address,
        json!({"sender": "ci", "commit": COMMIT, "rules": rules}).to_string(),
    )
    .await;

    let mut summaries = rules_page(address, "/v1/rules?limit=2").await;
    let first_cursor = rule_cursor(summaries.last().unwrap());
    outcomes(
        address,
        json!({"sender": "ci", "commit": COMMIT, "rules": [
            {"source": "a.test", "path": "checks", "id": "second",
                "version": "2.0", "kind": "check", "name": "鼐", "definition": {}, "files": {}},
            {"source": "b.test", "path": "checks", "id": "new",
                "version": "1.0", "kind": "check", "name": "Z", "definition": {}, "files": {}},
        ]})
        .to_string(),
    )
    .await;

    loop {
        let cursor = rule_cursor(summaries.last().unwrap());
        let page = rules_page(address, &rules_after(&cursor, 2)).await;
        if page.is_empty() {
            break;
        }
        assert_eq!(page.len(), 2);
        summaries.extend(page);
        assert!(summaries.len() <= expected.len());
    }
    assert_eq!(summaries.len(), expected.len());
    for (summary, (source, path, id, name)) in summaries.iter().zip(expected) {
        assert_eq!(summary["source"], source);
        assert_eq!(summary["path"], path);
        assert_eq!(summary["id"], id);
        assert_eq!(summary["version"], "1.0");
        assert_eq!(summary.get("name").and_then(Value::as_str), name);
        assert_eq!(summary["scan"], first_cursor["scan"]);
    }

    let fresh = rules_page(address, "/v1/rules").await;
    assert_eq!(fresh.len(), expected.len() + 1);
    assert_eq!(fresh.last().unwrap()["id"], "second");
    assert_eq!(fresh.last().unwrap()["version"], "2.0");

    let mut alias = rule_cursor(&fresh[0]);
    alias["version"] = json!(format!("{}.0", fresh[0]["version"].as_str().unwrap()));
    assert_eq!(
        rules_page(address, &rules_after(&alias, 2)).await,
        fresh[1..3]
    );

    let mut old_version = rule_cursor(fresh.last().unwrap());
    old_version["version"] = json!("1.0");
    for cursor in [
        old_version,
        json!({"source": "a.test", "path": "checks", "id": "second"}),
        json!({"scan": first_cursor["scan"], "source": "a.test", "path": "checks",
            "id": "second", "version": "01.0"}),
    ] {
        assert_eq!(
            read_registry(address, &rules_after(&cursor, 2)).await.0,
            400
        );
    }

    // A transaction can become visible after the first page with an earlier
    // registration timestamp. Reject this cursor rather than changing its scan.
    sqlx::query(
        "insert into rule_registrations
         (source, path, id, version, kind, digest, sender, commit_sha, registered_at)
         values ('b.test', 'checks', 'late', '1.0', 'check', 'digest', 'ci', $1, '2020-01-01T00:00:00Z')",
    )
    .bind(COMMIT)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        read_registry(address, &rules_after(&first_cursor, 2))
            .await
            .0,
        400
    );
}

// @verifies REQ-0029, REQ-0030
#[tokio::test(flavor = "multi_thread")]
async fn registry_distinguishes_empty_reads_from_bad_requests() {
    let database = migrated_postgres().await;
    let address = start_service(migrated_pool(&database).await).await;
    assert_eq!(
        read_registry(address, "/v1/rules").await,
        (200, "[]".into())
    );
    assert_eq!(
        read_registry(
            address,
            "/v1/rules/detail?source=github.com/team/rules&path=checks/quality&id=absent"
        )
        .await
        .0,
        404
    );
    for path in [
        "/v1/rules?limit=0",
        "/v1/rules?limit=201",
        "/v1/rules?limit=bad",
        "/v1/rules?limit=1&limit=2",
        "/v1/rules?before=bad",
        "/v1/rules?before=%7B%7D&before=%7B%7D",
        "/v1/rules?before=%7B%7D",
        "/v1/rules?before=%5B%22repo%22%2C%22rules%22%2C%22one%22%5D",
        "/v1/rules?extra=1",
        "/v1/rules/detail?source=repo&path=rules",
        "/v1/rules/detail?source=repo&path=rules&id=",
        "/v1/rules/detail?source=repo&path=rules&id=one&id=two",
        "/v1/rules/detail?source=repo&path=rules&id=one&extra=1",
    ] {
        assert_eq!(read_registry(address, path).await.0, 400, "{path}");
    }
}

fn batch(sender: &str, commit: &str, rules: &str) -> String {
    format!(r#"{{"sender":"{sender}","commit":"{commit}","rules":[{rules}]}}"#)
}

async fn stored_review(pool: &PgPool) -> Value {
    sqlx::query_scalar(
        "select jsonb_build_object( \
          'name', name, 'description', description, 'blocking', blocking, 'prompt', prompt, \
          'knowledge', knowledge::text, 'digest', digest, 'sender', sender, \
          'commit', commit_sha, 'registered_at', registered_at) \
         from rule_registrations where id = 'summary' and version = '2.10'",
    )
    .fetch_one(pool)
    .await
    .expect("the original review registration")
}

#[derive(Deserialize)]
struct ReviewInput {
    name: String,
    description: String,
    prompt: String,
    knowledge: Box<RawValue>,
}

// @verifies REQ-0023, REQ-0026
#[tokio::test(flavor = "multi_thread")]
async fn registrations_match_vectors_and_preserve_the_original() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;
    let vectors = vectors();
    let rules = vectors
        .iter()
        .map(|vector| vector.input.get())
        .collect::<Vec<_>>()
        .join(",");
    let first = outcomes(address, batch("ci", COMMIT, &rules)).await;
    assert_eq!(
        first,
        json!([
            {"outcome": "created", "digest": vectors[0].digest},
            {"outcome": "created", "digest": vectors[1].digest},
            {"outcome": "unchanged", "digest": vectors[2].digest},
            {"outcome": "conflict", "digest": vectors[3].digest},
        ])
    );

    let review: ReviewInput = serde_json::from_str(vectors[1].input.get()).unwrap();
    let original = stored_review(&pool).await;
    assert_eq!(original["name"], review.name);
    assert_eq!(original["description"], review.description);
    assert_eq!(original["prompt"], review.prompt);
    assert_eq!(original["blocking"], false);
    assert_eq!(original["sender"], "ci");
    assert_eq!(original["commit"], COMMIT);
    assert_eq!(original["digest"], vectors[1].digest);
    assert_eq!(original["knowledge"], review.knowledge.get());
    assert!(original["registered_at"].is_string());
    let check: Value = serde_json::from_str(vectors[0].input.get()).unwrap();
    let stored: (Value, Value) = sqlx::query_as(
        "select definition, file_manifest from rule_registrations where id = 'format'",
    )
    .fetch_one(&pool)
    .await
    .expect("store the definition and both file maps");
    assert_eq!(
        stored,
        (
            check["definition"].clone(),
            json!({"files": check["files"], "shared_files": check["shared_files"]}),
        )
    );

    let retry = outcomes(address, batch("another-ci", RETRY_COMMIT, &rules)).await;
    assert_eq!(
        retry,
        json!([
            {"outcome": "unchanged", "digest": vectors[0].digest},
            {"outcome": "unchanged", "digest": vectors[1].digest},
            {"outcome": "unchanged", "digest": vectors[2].digest},
            {"outcome": "conflict", "digest": vectors[3].digest},
        ])
    );

    let mut changed: Value = serde_json::from_str(vectors[1].input.get()).unwrap();
    changed["name"] = json!("New display name");
    let mut new_version = changed.clone();
    new_version["version"] = json!("2.11");
    let mixed = outcomes(
        address,
        batch(
            "another-ci",
            RETRY_COMMIT,
            &format!("{changed},{new_version}"),
        ),
    )
    .await;
    assert_eq!(mixed[0]["outcome"], "conflict");
    assert!(
        mixed[0]["digest"]
            .as_str()
            .unwrap()
            .starts_with("v2:sha256:")
    );
    assert_ne!(mixed[0]["digest"], vectors[1].digest);
    assert_eq!(mixed[1]["outcome"], "created");
    assert_eq!(stored_review(&pool).await, original);

    let stored_digest: String = sqlx::query_scalar(
        "select digest from rule_registrations where id = 'summary' and version = '2.11'",
    )
    .fetch_one(&pool)
    .await
    .expect("the next version exists alongside the original");
    assert_eq!(mixed[1]["digest"], stored_digest);
}

// @verifies REQ-0026
#[tokio::test(flavor = "multi_thread")]
async fn concurrent_repetitions_create_one_registration() {
    let database = migrated_postgres().await;
    let address = start_service(migrated_pool(&database).await).await;
    let body = batch("ci", COMMIT, vectors()[0].input.get());
    let alias = body.replace(r#""1.0""#, r#""1.0.0""#);
    let (first, second) = tokio::join!(outcomes(address, body), outcomes(address, alias));
    let mut statuses = [
        first[0]["outcome"].as_str().unwrap(),
        second[0]["outcome"].as_str().unwrap(),
    ];
    statuses.sort_unstable();
    assert_eq!(statuses, ["created", "unchanged"]);
    assert_eq!(first[0]["digest"], second[0]["digest"]);
}

// @verifies REQ-0027
#[tokio::test(flavor = "multi_thread")]
async fn invalid_batches_leave_the_registry_empty() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;
    let cases = vectors();
    let check = cases[0].input.get();
    let review = cases[1].input.get();
    let positional_rule = json!([
        "github.com/example/catalog",
        ".please/checks/format",
        "format",
        "1.0",
        "check"
    ]);
    let positional_envelope = format!(r#"["ci","{COMMIT}",[{check}]]"#);
    assert_eq!(submit(address, positional_envelope).await.0, 400);
    assert_eq!(
        submit(address, batch("ci", COMMIT, &positional_rule.to_string()))
            .await
            .0,
        400
    );
    for (label, invalid_rule) in [
        ("version syntax", check.replace("1.0", "01.0")),
        ("missing minor", check.replace("1.0", "1")),
        ("empty patch", check.replace("1.0", "1.2.")),
        ("extra version part", check.replace("1.0", "1.2.3.4")),
        (
            "version length",
            check.replace("1.0", &format!("1.{}", "2".repeat(63))),
        ),
        (
            "identity length",
            check.replace("github.com/example/catalog", &"📝".repeat(257)),
        ),
        ("unknown kind", check.replace("\"check\"", "\"integrity\"")),
        (
            "review-only fields",
            check.replace("\"check\"", "\"check\", \"blocking\": false"),
        ),
        (
            "missing blocking",
            review.replace("\"blocking\": false,", ""),
        ),
        (
            "null optional field",
            check.replace("\"check\"", "\"check\", \"name\": null"),
        ),
        (
            "duplicate rule field",
            check.replace("\"check\"", "\"check\", \"kind\": \"check\""),
        ),
        (
            "duplicate nested knowledge field",
            check.replace(
                "\"check\"",
                r#""check", "knowledge": {"items":[{"a": true, "\u0061": false}]}"#,
            ),
        ),
        (
            "normalized knowledge key collision",
            check.replace(
                "\"check\"",
                r#""check", "knowledge": {"\r\n": true, "\n": false}"#,
            ),
        ),
        (
            "invalid knowledge value",
            check.replace("\"check\"", r#""check", "knowledge": {"count": 1}"#),
        ),
    ] {
        let (status, _) = submit(
            address,
            batch("ci", COMMIT, &format!("{check},{invalid_rule}")),
        )
        .await;
        assert_eq!(status, 400, "{label}");
    }
    assert_eq!(submit(address, batch("ci", "invalid", check)).await.0, 400);
    assert_eq!(submit(address, batch("", COMMIT, check)).await.0, 400);
    assert_eq!(submit(address, batch("ci", COMMIT, "")).await.0, 400);
    let too_many = std::iter::repeat_n(check, 101)
        .collect::<Vec<_>>()
        .join(",");
    assert_eq!(submit(address, batch("ci", COMMIT, &too_many)).await.0, 400);
    let mut too_large = batch("ci", COMMIT, check);
    too_large.push_str(&" ".repeat(2 * 1024 * 1024));
    assert_eq!(submit(address, too_large).await.0, 413);

    let rows: i64 = sqlx::query_scalar("select count(*) from rule_registrations")
        .fetch_one(&pool)
        .await
        .expect("count registrations");
    assert_eq!(rows, 0);
}

// @verifies REQ-0027
#[tokio::test(flavor = "multi_thread")]
async fn registration_enforces_definition_and_file_manifest_bounds() {
    let database = migrated_postgres().await;
    let address = start_service(migrated_pool(&database).await).await;
    let vectors = vectors();
    let check: Value = serde_json::from_str(vectors[0].input.get()).unwrap();
    let hash = &check["files"]["check.sh"];
    let files = (0..4096)
        .map(|index| (format!("checks/{index}"), hash.clone()))
        .collect::<serde_json::Map<_, _>>();
    let definition = (0..256)
        .map(|index| (format!("key{index}"), json!(index)))
        .collect::<serde_json::Map<_, _>>();
    let mut excess_files = files.clone();
    excess_files.insert("extra".into(), hash.clone());
    let mut excess_properties = definition.clone();
    excess_properties.insert("extra".into(), json!(true));

    for (field, invalid) in [
        ("definition", json!([])),
        ("definition", json!({"value": 1.0})),
        (
            "definition",
            json!({"value": 9_223_372_036_854_775_808_u64}),
        ),
        ("definition", json!({"value": null})),
        ("definition", json!({"\r": true, "\n": false})),
        ("definition", json!(excess_properties)),
        ("definition", json!({("x".repeat(257)): true})),
        ("definition", json!({"values": vec![0; 1025]})),
        ("definition", json!({"value": "x".repeat(65537)})),
        ("files", json!(excess_files)),
        ("files", json!({("x".repeat(257)): hash})),
        ("files", json!({"": hash})),
        ("files", json!({"/absolute": hash})),
        ("files", json!({"dir/../relative": hash})),
        ("files", json!({"dir\\file": hash})),
        ("files", json!({"file": "sha256:abc"})),
        (
            "shared_files",
            json!({"file": format!("sha256:{}", "A".repeat(64))}),
        ),
    ] {
        let mut rule = check.clone();
        rule[field] = invalid;
        assert_eq!(
            submit(address, batch("ci", COMMIT, &rule.to_string()))
                .await
                .0,
            400,
            "{field}"
        );
    }

    let duplicate = vectors[0].input.get().replace(
        "\"timeout_seconds\": 30",
        r#""timeout_seconds": 30, "timeout_seconds": 31"#,
    );
    assert_eq!(
        submit(address, batch("ci", COMMIT, &duplicate)).await.0,
        400
    );
    for field in ["definition", "files"] {
        let mut rule = check.clone();
        rule.as_object_mut().unwrap().remove(field);
        assert_eq!(
            submit(address, batch("ci", COMMIT, &rule.to_string()))
                .await
                .0,
            400,
            "{field}"
        );
    }

    let mut bounded = check;
    bounded["definition"] = json!(definition);
    bounded["files"] = json!(files);
    bounded.as_object_mut().unwrap().remove("shared_files");
    let receipt = outcomes(address, batch("ci", COMMIT, &bounded.to_string())).await;
    assert_eq!(receipt[0]["outcome"], "created");
    bounded["shared_files"] = json!({});
    let retry = outcomes(address, batch("ci", COMMIT, &bounded.to_string())).await;
    assert_eq!(retry[0]["outcome"], "unchanged");
    assert_eq!(retry[0]["digest"], receipt[0]["digest"]);
}

fn legacy_member() -> Value {
    let vector = legacy_vector();
    let mut rule: Value = serde_json::from_str(vector.input.get()).unwrap();
    rule.as_object_mut().unwrap().remove("kind");
    rule["digest"] = json!(vector.digest);
    rule["enabled"] = json!(false);
    rule
}

async fn seed_legacy_member(pool: &PgPool) {
    seed_v1_check(pool, &legacy_member(), COMMIT).await;
}

fn member_rule() -> Value {
    json!({
        "source": "github.com/example/catalog", "path": ".please/checks/format",
        "id": "format", "version": "1.0", "kind": "check"
    })
}

fn set_member() -> Value {
    let rule = member_rule();
    json!({
        "source": rule["source"], "path": rule["path"], "id": rule["id"],
        "version": rule["version"], "digest": check_digest(&rule), "enabled": false
    })
}

async fn seed_member(pool: &PgPool) {
    seed_v2_check(pool, &member_rule(), COMMIT).await;
}

// @verifies REQ-0026, REQ-0027
#[tokio::test(flavor = "multi_thread")]
async fn v1_requests_are_invalid_and_v2_cannot_replace_stored_v1_registrations() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;
    let legacy = legacy_vector();
    seed_legacy_member(&pool).await;
    assert_eq!(
        submit(address, batch("ci", COMMIT, legacy.input.get()))
            .await
            .0,
        400
    );

    let v2 = &vectors()[0];
    let retry = outcomes(address, batch("ci", COMMIT, v2.input.get())).await;
    assert_eq!(retry, json!([{"outcome": "conflict", "digest": v2.digest}]));
    let stored: (String, bool) = sqlx::query_as(
        "select digest, definition is null and file_manifest is null from rule_registrations",
    )
    .fetch_one(&pool)
    .await
    .expect("read the original registration");
    assert_eq!(stored, (legacy.digest.clone(), true));
    let versions = rules_page(
        address,
        "/v1/rules/detail?source=github.com%2Fexample%2Fcatalog&path=.please%2Fchecks%2Fformat&id=format",
    )
    .await;
    assert_eq!(versions[0]["digest"], legacy.digest);
}

fn rule_set(members: &Value) -> Value {
    json!({
        "source": "github.com/example/sets",
        "path": ".",
        "id": "baseline",
        "version": "1.0",
        "definition": {},
        "members": members
    })
}

fn set_batch(sets: &[Value]) -> Value {
    json!({"sender": "ci", "commit": COMMIT, "sets": sets})
}

async fn set_outcomes(address: SocketAddr, batch: Value) -> Value {
    registration_outcomes(address, RULE_SET_ROUTE, batch.to_string()).await
}

// @verifies REQ-0026, REQ-0029, REQ-0030, REQ-0034, REQ-0035, REQ-0038, REQ-0039
#[tokio::test(flavor = "multi_thread")]
async fn registrations_and_reads_use_numeric_versions_and_preserve_the_first_spelling() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;
    let descending = ["2.0", "1.10.3", "1.10", "1.9.5", "1.2"];
    let rules = descending.map(|version| {
        json!({
            "source": "github.com/example/rules", "path": ".", "id": "format",
            "version": version, "kind": "check", "definition": {}, "files": {}
        })
    });
    let created = outcomes(
        address,
        json!({"sender": "ci", "commit": COMMIT, "rules": rules}).to_string(),
    )
    .await;
    assert!(
        created
            .as_array()
            .unwrap()
            .iter()
            .all(|receipt| receipt["outcome"] == "created")
    );

    let mut alias = rules[4].clone();
    alias["version"] = json!("1.2.0");
    let mut changed_rule = alias.clone();
    changed_rule["name"] = json!("Different");
    let retries = outcomes(
        address,
        json!({"sender": "ci", "commit": COMMIT, "rules": [alias, changed_rule]}).to_string(),
    )
    .await;
    assert_eq!(
        retries[0],
        json!({"outcome": "unchanged", "digest": created[4]["digest"]})
    );
    assert_eq!(retries[1]["outcome"], "conflict");

    let mut legacy_rule = rules[4].clone();
    legacy_rule["id"] = json!("legacy");
    let digest = seed_v2_check(&pool, &legacy_rule, COMMIT).await;
    let members = json!([{
        "source": alias["source"], "path": ".", "id": "legacy", "version": "1.2.0",
        "digest": digest, "enabled": true
    }]);
    let sets = descending.map(|version| {
        let mut set = rule_set(&members);
        set["version"] = json!(version);
        set
    });
    let created = set_outcomes(address, set_batch(&sets)).await;
    assert!(
        created
            .as_array()
            .unwrap()
            .iter()
            .all(|receipt| receipt["outcome"] == "created")
    );
    let mut alias_set = sets[4].clone();
    alias_set["version"] = json!("1.2.0");
    let mut changed_set = alias_set.clone();
    changed_set["members"][0]["enabled"] = json!(false);
    let retries = set_outcomes(address, set_batch(&[alias_set, changed_set])).await;
    assert_eq!(
        retries[0],
        json!({"outcome": "unchanged", "digest": created[4]["digest"]})
    );
    assert_eq!(retries[1]["outcome"], "conflict");

    let rule_history = "/v1/rules/detail?source=github.com%2Fexample%2Frules&path=.&id=format";
    let set_history = "/v1/rule-sets/detail?source=github.com%2Fexample%2Fsets&path=.&id=baseline";
    let versions = |rows: Vec<Value>| {
        rows.into_iter()
            .map(|row| row["version"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let ascending = ["1.2", "1.9.5", "1.10", "1.10.3", "2.0"];
    for history in [rule_history, set_history] {
        assert_eq!(versions(rules_page(address, history).await), ascending);
        assert_eq!(
            versions(rules_page(address, &format!("{history}&version=1.2.0")).await),
            ["1.2"]
        );
        assert_eq!(
            read_registry(address, &format!("{history}&version=1.2."))
                .await
                .0,
            400
        );
    }
    let history = rules_page(
        address,
        "/v1/rules/detail?source=github.com%2Fexample%2Frules&path=.&id=legacy",
    )
    .await;
    assert_eq!(
        versions(history[0]["rule_sets"].as_array().unwrap().clone()),
        ascending
    );
    assert_eq!(
        versions(rules_page(address, "/v1/rules?include_archived=true").await),
        ["2.0", "1.2"]
    );
    assert_eq!(
        versions(rules_page(address, "/v1/rule-sets?include_archived=true").await),
        ["2.0"]
    );
}

// @verifies REQ-0029, REQ-0030
#[tokio::test(flavor = "multi_thread")]
async fn rule_reads_include_memberships_for_the_exact_registered_version() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;
    let template = member_rule();
    let mut latest_rule = template.clone();
    latest_rule["version"] = json!("1.10");
    let mut other_source = latest_rule.clone();
    other_source["source"] = json!("github.com/example/local");
    let mut other_path = latest_rule.clone();
    other_path["path"] = json!(".please/checks/other");
    for rule in [&template, &other_source, &other_path] {
        seed_v2_check(&pool, rule, COMMIT).await;
    }
    let latest_digest = seed_v2_check(&pool, &latest_rule, COMMIT).await;

    let older_member = set_member();
    let mut latest_member = older_member.clone();
    latest_member["version"] = latest_rule["version"].clone();
    latest_member["digest"] = json!(latest_digest);

    let mut older = rule_set(&json!([older_member]));
    older["version"] = json!("2.2");
    let mut latest = rule_set(&json!([latest_member]));
    latest["version"] = json!("2.10");
    latest["name"] = json!("  <b>Baseline</b> & more\r\n");
    let mut intermediate = latest.clone();
    intermediate["version"] = json!("2.3");
    intermediate["name"] = json!("Previous display name");
    let mut second = rule_set(&json!([latest_member]));
    second["id"] = json!("second");
    let mut archived = rule_set(&json!([latest_member]));
    archived["id"] = json!("archive");
    let mut empty = rule_set(&json!([]));
    empty["id"] = json!("archive");
    empty["version"] = json!("2.0");
    let receipts = set_outcomes(
        address,
        set_batch(&[latest, empty, older, archived, intermediate, second]),
    )
    .await;
    assert_eq!(receipts.as_array().unwrap().len(), 6);
    assert!(
        receipts
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["outcome"] == "created")
    );

    let membership = |id, version, name| {
        json!({
            "source": "github.com/example/sets", "path": ".",
            "id": id, "version": version, "name": name,
        })
    };
    let baseline = membership("baseline", "2.10", "  <b>Baseline</b> & more\r\n");
    let second = membership("second", "1.0", "second");
    let page = rules_page(address, "/v1/rules?include_archived=true").await;
    assert_eq!(page.len(), 3);
    for summary in &page {
        assert_eq!(summary["version"], "1.10");
        let expected =
            if summary["source"] == template["source"] && summary["path"] == template["path"] {
                json!([baseline, second])
            } else {
                json!([])
            };
        assert_eq!(summary["rule_sets"], expected, "{summary}");
    }

    let versions = rules_page(
        address,
        "/v1/rules/detail?source=github.com/example/catalog&path=.please/checks/format&id=format",
    )
    .await;
    assert_eq!(versions.len(), 2);
    assert_eq!(versions[0]["version"], "1.0");
    assert_eq!(
        versions[0]["rule_sets"],
        json!([membership("baseline", "2.2", "baseline")])
    );
    assert_eq!(versions[1]["version"], "1.10");
    assert_eq!(
        versions[1]["rule_sets"],
        json!([
            membership("archive", "1.0", "archive"),
            membership("baseline", "2.3", "Previous display name"),
            baseline,
            second,
        ])
    );

    let list_schema: Value =
        serde_json::from_str(include_str!("../why/contracts/read/rules.schema.json")).unwrap();
    let detail_schema: Value =
        serde_json::from_str(include_str!("../why/contracts/read/rule.schema.json")).unwrap();
    let list = jsonschema::draft202012::new(&list_schema).unwrap();
    list.validate(&json!(page)).unwrap();
    let registry = jsonschema::Registry::new()
        .add("https://ledger.example/rules.schema.json", list_schema)
        .unwrap()
        .prepare()
        .unwrap();
    let detail = jsonschema::draft202012::options()
        .with_base_uri("https://ledger.example/rule.schema.json")
        .with_registry(&registry)
        .build(&detail_schema)
        .unwrap();
    detail.validate(&json!(versions)).unwrap();
}

async fn stored_set(pool: &PgPool) -> Value {
    sqlx::query_scalar(
        "select json_build_object( \
            'name', name, 'description', description, 'knowledge', knowledge::text, \
            'members', members, 'definition', definition, 'digest', digest, 'sender', sender, \
            'commit', commit_sha, 'registered_at', registered_at) \
         from rule_set_registrations where id = 'baseline' and version = '1.0'",
    )
    .fetch_one(pool)
    .await
    .expect("the original set version")
}

// @verifies REQ-0034, REQ-0035
#[tokio::test(flavor = "multi_thread")]
async fn set_registrations_preserve_the_original_and_store_new_versions() {
    const SET_DIGEST: &str =
        "v2:sha256:e142c3b569012f6cc52673c13e0622966398f792d43a07223bd4c3cfe60c9d1f";
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;
    seed_member(&pool).await;

    let members = json!([set_member()]);
    let mut set = rule_set(&members);
    set["name"] = json!("Original 📝");
    set["definition"] = json!({});
    set["description"] = json!("  <data>.\r\nSecond line.");
    set["knowledge"] = json!({
        "purpose": "Text & markup.\r\nSecond line.",
        "audience": "Repository owners",
        "commonality": "Formatting",
        "rules": [{"rule": "format", "role": "Check format."}],
        "admission": ["Formatting rules."],
        "execution_points": "Check"
    });
    let created = set_outcomes(address, set_batch(&[set.clone()])).await;
    assert_eq!(
        created,
        json!([{"outcome": "created", "digest": SET_DIGEST}])
    );
    let original = stored_set(&pool).await;
    assert_eq!(original["name"], set["name"]);
    assert_eq!(original["description"], set["description"]);
    assert_eq!(original["knowledge"], set["knowledge"].to_string());
    assert_eq!(original["members"], members);
    assert_eq!(original["definition"], set["definition"]);
    assert_eq!(original["sender"], "ci");
    assert_eq!(original["commit"], COMMIT);
    assert_eq!(original["digest"], SET_DIGEST);
    assert!(original["registered_at"].is_string());

    let mut renamed = set.clone();
    renamed["name"] = json!("Different display name");
    let mut changed = set.clone();
    changed["members"][0]["enabled"] = json!(true);
    let mut next = changed.clone();
    next["version"] = json!("1.1");
    let mut request = set_batch(&[set.clone(), renamed, changed, next]);
    request["commit"] = json!(RETRY_COMMIT);
    request["sender"] = json!("another-ci");
    let receipts = set_outcomes(address, request).await;
    assert_eq!(
        receipts[0],
        json!({"outcome":"unchanged","digest":SET_DIGEST})
    );
    assert_eq!(receipts[1]["outcome"], "conflict");
    assert_eq!(receipts[2]["outcome"], "conflict");
    assert_eq!(receipts[3]["outcome"], "created");
    assert_eq!(receipts[2]["digest"], receipts[3]["digest"]);
    assert_ne!(receipts[1]["digest"], SET_DIGEST);
    assert_ne!(receipts[2]["digest"], SET_DIGEST);
    assert_eq!(stored_set(&pool).await, original);

    let new_digest: String =
        sqlx::query_scalar("select digest from rule_set_registrations where version = '1.1'")
            .fetch_one(&pool)
            .await
            .expect("the second version exists");
    assert_eq!(receipts[3]["digest"], new_digest);
}

// @verifies REQ-0076
#[tokio::test(flavor = "multi_thread")]
async fn member_facts_are_stored_read_back_and_enter_the_digest() {
    const DETAIL: &str =
        "/v1/rule-sets/detail?source=github.com%2Fexample%2Fsets&path=.&id=baseline";
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;
    seed_member(&pool).await;

    let plain = json!([set_member()]);
    let mut with_facts = set_member();
    with_facts["execution_points"] = json!(["check", "Pre_Push 1", "a".repeat(128)]);
    with_facts["file_change_triggers"] = json!(true);
    let mut partial = set_member();
    partial["file_change_triggers"] = json!(false);
    let mut other = rule_set(&json!([with_facts.clone(), partial.clone(), set_member()]));
    other["version"] = json!("2.0");

    let created = set_outcomes(address, set_batch(&[rule_set(&plain), other])).await;
    assert_eq!(created[0]["outcome"], "created");
    assert_eq!(created[1]["outcome"], "created");

    let (status, body) = read_registry(address, DETAIL).await;
    assert_eq!(status, 200);
    let versions: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(versions[0]["members"], plain);
    assert_eq!(
        versions[1]["members"],
        json!([with_facts.clone(), partial, set_member()])
    );

    let same_members = rule_set(&json!([with_facts.clone()]));
    let mut facts_probe = rule_set(&json!([with_facts]));
    facts_probe["version"] = json!("4.0");
    let probes = set_outcomes(address, set_batch(&[facts_probe, same_members])).await;
    assert_ne!(probes[0]["digest"], created[0]["digest"]);
    assert_eq!(probes[0]["outcome"], "created");
    assert_eq!(probes[1]["outcome"], "conflict");

    let mut retry = rule_set(&plain);
    retry["members"][0]["execution_points"] = json!(["commit-msg"]);
    let retried = set_outcomes(address, set_batch(&[retry])).await;
    assert_eq!(retried[0]["outcome"], "conflict");
    let (_, body) = read_registry(address, DETAIL).await;
    let after: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(after[0]["members"], plain);
}

#[tokio::test(flavor = "multi_thread")]
async fn rejects_invalid_member_facts() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool).await;
    for (field, value) in [
        ("execution_points", json!([])),
        ("execution_points", json!(["check", "check"])),
        ("execution_points", json!([""])),
        ("execution_points", json!(["a".repeat(129)])),
        ("execution_points", json!(["che\u{0}ck"])),
        (
            "execution_points",
            json!((0..65).map(|n| n.to_string()).collect::<Vec<_>>()),
        ),
        ("execution_points", json!("check")),
        ("file_change_triggers", json!("yes")),
    ] {
        let mut member = set_member();
        member[field] = value;
        let body = set_batch(&[rule_set(&json!([member]))]).to_string();
        assert_eq!(
            submit_to(address, RULE_SET_ROUTE, body).await.0,
            400,
            "{field}"
        );
    }
}

// @verifies REQ-0038, REQ-0039
#[tokio::test(flavor = "multi_thread")]
async fn reads_paged_rule_sets_and_full_version_histories() {
    const LIST: &str = "/v1/rule-sets?include_archived=true";
    const DETAIL: &str =
        "/v1/rule-sets/detail?source=github.com%2Fexample%2Fsets&path=quality%2Fone%20%26%20two%2B";
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;
    assert_eq!(rules_page(address, LIST).await, Vec::<Value>::new());
    seed_member(&pool).await;

    let mut latest = rule_set(&json!([set_member()]));
    latest["path"] = json!("quality/one & two+");
    latest["version"] = json!("10.0");
    latest["name"] = json!("<b>Baseline</b>");
    latest["description"] = json!("  Text & markup.\r\nSecond line.");
    latest["knowledge"] = json!({
        "purpose": "Text & markup.\r\nSecond line.",
        "audience": "Repository owners",
        "commonality": "Formatting",
        "rules": [{"rule": "format", "role": "Check format."}],
        "admission": ["Formatting rules."],
        "execution_points": "Check"
    });
    let mut older = latest.clone();
    older["version"] = json!("2.10");
    older.as_object_mut().unwrap().remove("name");
    older.as_object_mut().unwrap().remove("description");
    older.as_object_mut().unwrap().remove("knowledge");
    older["members"][0]["enabled"] = json!(true);
    let mut oldest = older.clone();
    oldest["version"] = json!("2.2");
    oldest["members"] = json!([]);
    let mut other = rule_set(&json!([]));
    other["id"] = json!("other");

    let sets = vec![latest.clone(), older.clone(), oldest.clone(), other];
    let receipts = set_outcomes(address, set_batch(&sets)).await;
    assert!(
        receipts
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["outcome"] == "created")
    );
    let page = rules_page(address, "/v1/rule-sets?include_archived=true&limit=1").await;
    assert_eq!(
        page,
        [json!({
            "source": latest["source"], "path": latest["path"], "id": latest["id"],
            "version": "10.0", "name": latest["name"], "description": latest["description"],
            "member_count": 1, "archived": true, "scan": page[0]["scan"],
        })]
    );
    let scan = &page[0]["scan"];
    assert_eq!(scan["registrations"], 4);

    let (status, body) = read_registry(address, &format!("{DETAIL}&id=baseline")).await;
    assert_eq!(status, 200, "{body}");
    let mut history: Vec<Value> = serde_json::from_str(&body).unwrap();
    for version in &mut history {
        let time = version
            .as_object_mut()
            .unwrap()
            .remove("registered_at")
            .unwrap();
        assert!(time.as_str().unwrap().ends_with('Z'));
    }
    let expected = [oldest, older, latest.clone()]
        .into_iter()
        .zip([2, 1, 0])
        .map(|(mut set, index)| {
            set["digest"] = receipts[index]["digest"].clone();
            set["commit"] = json!(COMMIT);
            set.as_object_mut().unwrap().remove("definition");
            set
        })
        .collect::<Vec<_>>();
    assert_eq!(history, expected);

    latest["version"] = json!("10.1");
    latest["name"] = json!("Z renamed");
    let mut request = set_batch(&[latest]);
    request["commit"] = json!(RETRY_COMMIT);
    assert_eq!(
        set_outcomes(address, request).await[0]["outcome"],
        "created"
    );

    let continuation = registry_after(LIST, &rule_cursor(&page[0]), 2);
    assert_eq!(
        rules_page(address, &continuation).await,
        [json!({
            "source": "github.com/example/sets", "path": ".", "id": "other",
            "version": "1.0", "name": "other", "member_count": 0, "archived": true,
            "scan": scan,
        })]
    );
    let fresh_page = rules_page(address, LIST).await;
    assert_eq!(fresh_page.len(), 2);
    assert_eq!(fresh_page[1]["version"], "10.1");
    assert_eq!(fresh_page[1]["name"], "Z renamed");

    let mut stale_anchor = rule_cursor(&page[0]);
    stale_anchor["version"] = json!("2.10");
    let bad_cursor = registry_after(LIST, &stale_anchor, 2);
    for path in [
        bad_cursor.as_str(),
        "/v1/rule-sets?limit=201",
        "/v1/rule-sets?limit=1&limit=2",
        DETAIL,
    ] {
        assert_eq!(read_registry(address, path).await.0, 400, "{path}");
    }
    assert_eq!(
        read_registry(address, &format!("{DETAIL}&id=missing"))
            .await
            .0,
        404
    );
}

// @verifies REQ-0035
#[tokio::test(flavor = "multi_thread")]
async fn reports_all_invalid_members_without_inserting_the_failed_sets() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;
    seed_member(&pool).await;

    let matching = set_member();
    let mut missing = matching.clone();
    missing["version"] = json!("1.1");
    let mut mismatch = matching.clone();
    mismatch["digest"] = json!(format!("v2:sha256:{}", "0".repeat(64)));
    let invalid = rule_set(&json!([missing, matching, mismatch]));
    let mut valid = rule_set(&json!([]));
    valid["id"] = json!("empty");
    let receipts = set_outcomes(address, set_batch(&[invalid, valid])).await;
    assert_eq!(
        receipts[0],
        json!({"outcome": "invalid_members", "failures": [
            {"member_index": 0, "reason": "unregistered"},
            {"member_index": 2, "reason": "digest_mismatch"}
        ]})
    );
    assert_eq!(receipts[1]["outcome"], "created");
    let stored_ids: Vec<String> = sqlx::query_scalar("select id from rule_set_registrations")
        .fetch_all(&pool)
        .await
        .expect("read stored sets");
    assert_eq!(stored_ids, ["empty"]);
}

// @verifies REQ-0033
#[tokio::test(flavor = "multi_thread")]
async fn rejects_malformed_rule_set_batches_before_any_writes() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;
    let valid = rule_set(&json!([]));
    let mut unknown_field = valid.clone();
    unknown_field["members"] = json!([set_member()]);
    unknown_field["members"][0]["unexpected"] = json!(true);
    let mut long_name = valid.clone();
    long_name["name"] = json!("📝".repeat(81));
    let mut bad_host = valid.clone();
    bad_host["source"] = json!("github.com:443/example/sets");
    let mut bad_knowledge = valid.clone();
    bad_knowledge["knowledge"] = json!({"purpose": "missing required fields"});
    for version in ["1", "1.2.3.4", "01.2", "1.2."] {
        let mut bad_set = valid.clone();
        bad_set["version"] = json!(version);
        let mut bad_member = valid.clone();
        bad_member["members"] = json!([set_member()]);
        bad_member["members"][0]["version"] = json!(version);
        for invalid in [bad_set, bad_member] {
            let body = set_batch(&[valid.clone(), invalid]).to_string();
            assert_eq!(submit_to(address, RULE_SET_ROUTE, body).await.0, 400);
        }
    }
    for invalid in [
        unknown_field,
        long_name,
        bad_host,
        bad_knowledge,
        rule_set(&json!(vec![set_member(); 257])),
    ] {
        let body = set_batch(&[valid.clone(), invalid]).to_string();
        assert_eq!(submit_to(address, RULE_SET_ROUTE, body).await.0, 400);
    }
    let mut body = set_batch(std::slice::from_ref(&valid)).to_string();
    let duplicate = body.replace(r#""version":"1.0""#, r#""version":"1.0","version":"1.0""#);
    assert_eq!(submit_to(address, RULE_SET_ROUTE, duplicate).await.0, 400);
    let oversized_batch = set_batch(&vec![valid; 101]).to_string();
    assert_eq!(
        submit_to(address, RULE_SET_ROUTE, oversized_batch).await.0,
        400
    );
    body.push_str(&" ".repeat(2 * 1024 * 1024));
    assert_eq!(submit_to(address, RULE_SET_ROUTE, body).await.0, 413);
    let count: i64 = sqlx::query_scalar("select count(*) from rule_set_registrations")
        .fetch_one(&pool)
        .await
        .expect("count registrations");
    assert_eq!(count, 0);
}

// @verifies REQ-0034, REQ-0076
#[tokio::test(flavor = "multi_thread")]
async fn every_covered_set_field_changes_the_digest() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;
    seed_member(&pool).await;

    let mut base = rule_set(&json!([set_member()]));
    base["name"] = json!("Baseline");
    base["description"] = json!("Checks.");
    base["knowledge"] = json!({
        "purpose": "Keep changes releasable.", "audience": "Maintainers",
        "commonality": "Fast checks.", "rules": [{"rule": "format", "role": "Formatting"}],
        "admission": ["Runs offline."], "execution_points": "pre-commit"
    });
    base["definition"] = json!({"run_at": ["pre-push"], "retries": 3});
    base["members"][0]["execution_points"] = json!(["pre-push"]);
    base["members"][0]["file_change_triggers"] = json!(false);

    let mut variants = vec![base.clone()];
    for (field, value) in [
        ("name", json!("Renamed")),
        ("description", json!("Other checks.")),
        (
            "knowledge",
            json!({
                "purpose": "Keep changes shippable.", "audience": "Maintainers",
                "commonality": "Fast checks.", "rules": [{"rule": "format", "role": "Formatting"}],
                "admission": ["Runs offline."], "execution_points": "pre-commit"
            }),
        ),
        ("definition", json!({"run_at": ["ci"], "retries": 3})),
        ("definition", json!({"run_at": ["pre-push"], "retries": 4})),
    ] {
        let mut variant = base.clone();
        variant[field] = value;
        variants.push(variant);
    }
    for (field, value) in [
        ("enabled", json!(true)),
        ("execution_points", json!(["ci"])),
        ("file_change_triggers", json!(true)),
    ] {
        let mut variant = base.clone();
        variant["members"][0][field] = value;
        variants.push(variant);
    }
    for (index, variant) in variants.iter_mut().enumerate() {
        variant["version"] = json!(format!("1.{index}"));
    }

    let receipts = set_outcomes(address, set_batch(&variants)).await;
    let digests: std::collections::HashSet<&str> = receipts
        .as_array()
        .unwrap()
        .iter()
        .map(|receipt| {
            assert_eq!(receipt["outcome"], "created", "{receipt}");
            receipt["digest"].as_str().unwrap()
        })
        .collect();
    assert_eq!(digests.len(), variants.len());
}

// @verifies REQ-0033, REQ-0034, REQ-0035
#[tokio::test(flavor = "multi_thread")]
async fn v1_shaped_set_requests_fail_and_v1_registrations_stay_readable() {
    const DETAIL: &str =
        "/v1/rule-sets/detail?source=github.com%2Fexample%2Fsets&path=.&id=baseline";
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;
    seed_legacy_member(&pool).await;

    let mut without_definition = rule_set(&json!([]));
    without_definition
        .as_object_mut()
        .unwrap()
        .remove("definition");
    let mut versioned = rule_set(&json!([]));
    versioned["definition"] = json!({"version": "1.0"});
    let v1_digest = rule_set(&json!([legacy_member()]));
    for invalid in [without_definition, versioned, v1_digest] {
        let body = set_batch(&[invalid]).to_string();
        assert_eq!(submit_to(address, RULE_SET_ROUTE, body).await.0, 400);
    }

    let mut legacy_only = legacy_member();
    legacy_only["digest"] = json!(format!("v2:sha256:{}", "0".repeat(64)));
    let receipts = set_outcomes(address, set_batch(&[rule_set(&json!([legacy_only]))])).await;
    assert_eq!(
        receipts,
        json!([{"outcome": "invalid_members", "failures": [
            {"member_index": 0, "reason": "unregistered"}
        ]}])
    );

    let legacy_digest = format!("v1:sha256:{}", "1".repeat(64));
    sqlx::query(
        "insert into rule_set_registrations
             (source, path, id, version, members, digest, sender, commit_sha)
         values ('github.com/example/sets', '.', 'baseline', '1.0', '[]', $1, 'ci', $2)",
    )
    .bind(&legacy_digest)
    .bind(COMMIT)
    .execute(&pool)
    .await
    .expect("seed a v1 set registration");
    let (status, body) = read_registry(address, DETAIL).await;
    assert_eq!(status, 200);
    let versions: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(versions[0]["digest"], legacy_digest);
    assert_eq!(versions[0]["members"], json!([]));
    let retry = set_outcomes(address, set_batch(&[rule_set(&json!([]))])).await;
    assert_eq!(retry[0]["outcome"], "conflict");
}

// @verifies REQ-0034
#[tokio::test(flavor = "multi_thread")]
async fn rule_set_reads_with_scheme_1_member_digests_satisfy_the_response_schema() {
    const DETAIL: &str =
        "/v1/rule-sets/detail?source=github.com%2Fexample%2Fsets&path=.&id=baseline";
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;

    let member = legacy_member();
    let members = json!([{
        "source": member["source"], "path": member["path"], "id": member["id"],
        "version": member["version"], "digest": member["digest"], "enabled": false
    }]);
    sqlx::query(
        "insert into rule_set_registrations
             (source, path, id, version, members, digest, sender, commit_sha)
         values ('github.com/example/sets', '.', 'baseline', '1.0', $1::text::json, $2, 'ci', $3)",
    )
    .bind(members.to_string())
    .bind(format!("v1:sha256:{}", "1".repeat(64)))
    .bind(COMMIT)
    .execute(&pool)
    .await
    .expect("seed a set version with scheme 1 member digests");

    let (status, body) = read_registry(address, DETAIL).await;
    assert_eq!(status, 200);
    let versions: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(versions[0]["members"], members);

    let schema = |path: &str| -> Value {
        serde_json::from_str(&std::fs::read_to_string(format!("why/contracts/{path}")).unwrap())
            .unwrap()
    };
    let registry = jsonschema::Registry::new()
        .add(
            "https://ledger.example/ingest/rule-set-registration.schema.json",
            schema("ingest/rule-set-registration.schema.json"),
        )
        .unwrap()
        .add(
            "https://ledger.example/read/rules.schema.json",
            schema("read/rules.schema.json"),
        )
        .unwrap()
        .add(
            "https://ledger.example/read/rule.schema.json",
            schema("read/rule.schema.json"),
        )
        .unwrap()
        .prepare()
        .unwrap();
    let detail = jsonschema::draft202012::options()
        .with_base_uri("https://ledger.example/read/rule-set.schema.json")
        .with_registry(&registry)
        .build(&schema("read/rule-set.schema.json"))
        .unwrap();
    detail.validate(&versions).unwrap();
}
