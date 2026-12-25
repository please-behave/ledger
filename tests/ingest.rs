mod support {
    pub mod http_post;
    pub mod http_response;
    pub mod migrated;
    pub mod postgres;
}

use chrono::{DateTime, SubsecRound, TimeDelta, Utc};
use ledger::{attestation::Envelope, http};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::net::SocketAddr;
use support::http_post::post;
use support::migrated::{migrated_pool, migrated_postgres};
use tokio::net::TcpListener;
use uuid::Uuid;

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const OTHER_COMMIT: &str = "89abcdef0123456789abcdef0123456789abcdef";

fn envelope() -> Value {
    json!({
        "sender": "ci",
        "attestation": {
            "schema_version": 1,
            "repository": "github.com/owner/name",
            "commit": COMMIT,
            "execution_points": ["pre-push", "ci"],
            "overall": "FAIL",
            "results": [
                {"id": "format", "kind": "check", "status": "PASS"},
                {"id": "review", "kind": "review", "status": "WARN"},
                {"id": "hooks", "kind": "integrity", "status": "NOT_RUN"}
            ]
        }
    })
}

fn rule_metadata() -> Value {
    json!({
        "source": "github.com/owner/rules",
        "path": "checks/format",
        "id": "format",
        "version": "2.0",
        "digest": "v1:sha256:example"
    })
}

fn rule_set_binding() -> Value {
    json!({
        "source": "github.com/owner/rules",
        "path": ".",
        "id": "conventions",
        "version": "2.0",
        "execution_points": ["ci", "pre-push"]
    })
}

async fn start_service(pool: PgPool) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(http::run(listener, pool));
    address
}

async fn ingest(address: SocketAddr, body: String) -> (u16, String) {
    tokio::task::spawn_blocking(move || post(address, "/v1/attestations", &body))
        .await
        .expect("the request finishes")
}

async fn count(pool: &PgPool, table: &'static str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!("select count(*) from {table}")))
        .fetch_one(pool)
        .await
        .expect("count the rows")
}

async fn assert_nothing_stored(pool: &PgPool) {
    assert_eq!(count(pool, "attestations").await, 0);
    assert_eq!(count(pool, "attestation_results").await, 0);
}

fn id_of(body: &str) -> Uuid {
    let body: Value = serde_json::from_str(body).expect("a JSON body");
    body["id"]
        .as_str()
        .expect("the body names the id")
        .parse()
        .expect("the id is a UUID")
}

// @verifies REQ-0065, REQ-0066: ingest preserves an optional UUID and appends complete link batches.
#[tokio::test]
async fn stores_run_ids_and_rejects_invalid_link_batches() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let run_id = "0192F0A0-0000-7000-8000-000000000001";
    let other_run = "0192f0a0-0000-7000-8000-000000000002";
    let mut report = envelope();
    for invalid in [Value::Null, json!("0192f0a0000070008000000000000001")] {
        report["attestation"]["run_id"] = invalid;
        assert_eq!(ingest(address, report.to_string()).await.0, 400);
    }
    assert_nothing_stored(&pool).await;

    report["attestation"]["run_id"] = json!(run_id);
    let (status, body) = ingest(address, report.to_string()).await;
    assert_eq!(status, 201);
    let stored: (Uuid, Value) =
        sqlx::query_as("select run_id, document from attestations where id = $1")
            .bind(id_of(&body))
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stored, (run_id.parse().unwrap(), report));

    let request = json!({
        "repository": "github.com/owner/name",
        "commit": COMMIT,
        "sender": "ci",
        "run_ids": [run_id, other_run]
    });
    for (field, invalid) in [
        ("run_ids", json!([run_id, "invalid"])),
        ("run_ids", json!([])),
        ("run_ids", json!(vec![run_id; 101])),
        ("commit", json!("abcdef")),
        ("sender", json!("")),
        ("repository", json!("github.com/owner/name\0")),
        ("unknown", json!(true)),
    ] {
        let mut request = request.clone();
        request[field] = invalid;
        let (status, body) = tokio::task::spawn_blocking(move || {
            post(address, "/v1/commit-links", &request.to_string())
        })
        .await
        .unwrap();
        assert_eq!(status, 400, "{field}");
        assert_eq!(body, "");
    }
    assert_eq!(count(&pool, "commit_links").await, 0);

    let body = request.to_string();
    let (status, body) =
        tokio::task::spawn_blocking(move || post(address, "/v1/commit-links", &body))
            .await
            .unwrap();
    assert_eq!(status, 201);
    assert_eq!(body, "");
    let rows: Vec<(Uuid, String, String, String)> = sqlx::query_as(
        "select run_id, repository, sender, commit_sha from commit_links order by run_id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        rows,
        [run_id, other_run].map(|id| (
            id.parse().unwrap(),
            "github.com/owner/name".into(),
            "ci".into(),
            COMMIT.into()
        ))
    );

    let schema = serde_json::from_str(include_str!(
        "../why/contracts/ingest/commit-link.schema.json"
    ))
    .unwrap();
    let validator = jsonschema::validator_for(&schema).unwrap();
    for (length, status) in [(2048, 201), (2049, 400)] {
        let mut bounded = request.clone();
        bounded["repository"] = json!("r".repeat(length));
        assert_eq!(validator.is_valid(&bounded), status == 201);
        assert_eq!(
            tokio::task::spawn_blocking(move || {
                post(address, "/v1/commit-links", &bounded.to_string())
            })
            .await
            .unwrap(),
            (status, String::new())
        );
    }
}

fn push_record() -> Value {
    json!({
        "repository": "github.com/owner/name",
        "sender": "ci",
        "run_id": "0192f0a0-0000-7000-8000-0000000000ff",
        "ref_updates": [
            {"ref": "refs/heads/main", "old": COMMIT, "new": OTHER_COMMIT},
            {"ref": "refs/heads/topic", "old": null, "new": COMMIT}
        ],
        "commits": [
            {"commit": COMMIT, "run_ids": ["0192f0a0-0000-7000-8000-000000000001"]},
            {"commit": OTHER_COMMIT, "run_ids": [
                "0192f0a0-0000-7000-8000-000000000002",
                "0192F0A0-0000-7000-8000-000000000003"
            ]}
        ],
        "truncated": false
    })
}

fn push_schema() -> jsonschema::Validator {
    let schema = serde_json::from_str(include_str!("../why/contracts/ingest/push.schema.json"))
        .expect("parse the push schema");
    jsonschema::validator_for(&schema).expect("compile the push schema")
}

async fn send_push(address: SocketAddr, body: String) -> (u16, String) {
    tokio::task::spawn_blocking(move || post(address, "/v1/pushes", &body))
        .await
        .expect("the request finishes")
}

async fn assert_no_push_stored(pool: &PgPool) {
    for table in ["pushes", "push_ref_updates", "push_commits", "commit_links"] {
        assert_eq!(count(pool, table).await, 0, "{table}");
    }
}

// @verifies REQ-0118: a push is appended with its ref updates, commits and one link per commit and run.
#[tokio::test]
async fn a_valid_push_is_stored_with_its_links() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let mut record = push_record();
    record["repository"] = json!("github.com/Owner/Name");
    assert_eq!(
        send_push(address, record.to_string()).await,
        (201, String::new())
    );

    let (push_id, repository, sender, run_id): (i64, String, String, Uuid) =
        sqlx::query_as("select id, repository, sender, run_id from pushes")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        (
            repository.as_str(),
            sender.as_str(),
            run_id.to_string().as_str()
        ),
        (
            "github.com/owner/name",
            "ci",
            "0192f0a0-0000-7000-8000-0000000000ff"
        )
    );
    let updates: Vec<(i64, i32, String, Option<String>, String)> = sqlx::query_as(
        "select push_id, position, ref_name, old_sha, new_sha from push_ref_updates order by id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        updates,
        [
            (
                push_id,
                0,
                "refs/heads/main".into(),
                Some(COMMIT.into()),
                OTHER_COMMIT.into()
            ),
            (push_id, 1, "refs/heads/topic".into(), None, COMMIT.into()),
        ]
    );
    let commits: Vec<(i64, String, i32, String)> = sqlx::query_as(
        "select push_id, repository, position, commit_sha from push_commits order by id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        commits,
        [
            (push_id, "github.com/owner/name".into(), 0, COMMIT.into()),
            (
                push_id,
                "github.com/owner/name".into(),
                1,
                OTHER_COMMIT.into()
            ),
        ]
    );
    let links: Vec<(Uuid, String, String, String, Option<i64>)> = sqlx::query_as(
        "select run_id, repository, sender, commit_sha, push_id from commit_links order by id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        links,
        [(1, COMMIT), (2, OTHER_COMMIT), (3, OTHER_COMMIT)].map(|(run, commit)| (
            Uuid::from_u128(0x0192f0a0_0000_7000_8000_000000000000 | run),
            "github.com/owner/name".into(),
            "ci".into(),
            commit.into(),
            Some(push_id)
        ))
    );

    let mut without_runs = push_record();
    without_runs.as_object_mut().unwrap().remove("run_id");
    without_runs["commits"] = json!([{"commit": COMMIT, "run_ids": []}]);
    without_runs["truncated"] = json!(true);
    assert_eq!(
        send_push(address, without_runs.to_string()).await,
        (201, String::new())
    );
    let flags: Vec<bool> = sqlx::query_scalar("select truncated from pushes order by id")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(flags, [false, true]);
    assert_eq!(count(&pool, "push_commits").await, 3);
    assert_eq!(count(&pool, "commit_links").await, 3);
}

// @verifies REQ-0118: every bound of a push is rejected with 400 and nothing is stored.
#[tokio::test]
async fn invalid_pushes_are_rejected_without_storing_anything() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let run = |number: usize| format!("0192f0a0-0000-7000-8000-{number:012x}");
    let update = json!({"ref": "refs/heads/main", "old": null, "new": COMMIT});
    let commit_with =
        |runs: usize| json!({"commit": COMMIT, "run_ids": (0..runs).map(run).collect::<Vec<_>>()});
    let invalid: Vec<(&str, Value)> = vec![
        ("repository", json!("")),
        ("repository", json!("r".repeat(2049))),
        ("repository", json!("github.com/owner/name\0")),
        ("sender", json!("")),
        ("sender", json!("c\0i")),
        ("run_id", json!(null)),
        ("run_id", json!("0192f0a0000070008000000000000001")),
        ("ref_updates", json!([])),
        ("ref_updates", json!(vec![update.clone(); 21])),
        (
            "ref_updates",
            json!([{"ref": "", "old": null, "new": COMMIT}]),
        ),
        (
            "ref_updates",
            json!([{"ref": "refs/heads/\0", "old": null, "new": COMMIT}]),
        ),
        (
            "ref_updates",
            json!([{"ref": "refs/heads/main", "new": COMMIT}]),
        ),
        (
            "ref_updates",
            json!([{"ref": "refs/heads/main", "old": "abcdef", "new": COMMIT}]),
        ),
        (
            "ref_updates",
            json!([{"ref": "refs/heads/main", "old": null, "new": null}]),
        ),
        (
            "ref_updates",
            json!([{"ref": "refs/heads/main", "old": null, "new": COMMIT, "x": 1}]),
        ),
        ("commits", json!([])),
        ("commits", json!(vec![commit_with(0); 101])),
        ("commits", json!([{"commit": "abcdef", "run_ids": []}])),
        ("commits", json!([{"commit": COMMIT}])),
        (
            "commits",
            json!([{"commit": COMMIT, "run_ids": ["invalid"]}]),
        ),
        ("commits", json!([commit_with(101)])),
        ("commits", json!(vec![commit_with(91); 11])),
        ("truncated", json!(null)),
        ("truncated", json!("false")),
        ("unknown", json!(true)),
    ];
    let schema = push_schema();
    assert!(schema.is_valid(&push_record()));
    for (field, value) in invalid {
        let mut record = push_record();
        record[field] = value.clone();
        // The schema cannot count the run IDs of all commits together.
        let over_total = field == "commits" && value.as_array().is_some_and(|c| c.len() == 11);
        assert_eq!(schema.is_valid(&record), over_total, "{field}: {value}");
        assert_eq!(
            send_push(address, record.to_string()).await,
            (400, String::new()),
            "{field}: {value}"
        );
    }
    for required in [
        "repository",
        "sender",
        "ref_updates",
        "commits",
        "truncated",
    ] {
        let mut record = push_record();
        record.as_object_mut().unwrap().remove(required);
        assert!(!schema.is_valid(&record), "{required}");
        assert_eq!(
            send_push(address, record.to_string()).await.0,
            400,
            "{required}"
        );
    }
    assert_eq!(send_push(address, "[]".into()).await.0, 400);
    assert_no_push_stored(&pool).await;

    let mut largest = push_record();
    largest["repository"] = json!("r".repeat(2048));
    largest["commits"] = json!(vec![commit_with(100); 10]);
    largest["ref_updates"] = json!(vec![update; 20]);
    assert!(schema.is_valid(&largest));
    assert_eq!(send_push(address, largest.to_string()).await.0, 201);
}

// @verifies REQ-0118: a push that cannot be stored returns 500 and leaves nothing behind.
#[tokio::test]
async fn a_push_that_cannot_be_stored_leaves_nothing_behind() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    sqlx::query("alter table commit_links rename to unavailable_commit_links")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        send_push(address, push_record().to_string()).await,
        (500, String::new())
    );
    sqlx::query("alter table unavailable_commit_links rename to commit_links")
        .execute(&pool)
        .await
        .unwrap();
    assert_no_push_stored(&pool).await;
}

// @verifies REQ-0010: a valid envelope is appended with all of its results.
// @verifies REQ-0013: the received envelope is stored as received.
// @verifies REQ-0024: an envelope with no rule metadata is still accepted.
// @verifies REQ-0036, REQ-0037: omitted bindings are accepted and stored as an empty list.
#[tokio::test(flavor = "multi_thread")]
async fn a_valid_envelope_is_stored_with_its_results() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;

    let (status, body) = ingest(address, envelope().to_string()).await;

    assert_eq!(status, 201);
    let id = id_of(&body);
    let row: (String, String, String, Vec<String>, String, i32, Value, Value) = sqlx::query_as(
        "select sender, repository, commit_sha, execution_points, overall, schema_version, document, rule_sets \
         from attestations where id = $1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .expect("the attestation is stored");
    assert_eq!(row.0, "ci");
    assert_eq!(row.1, "github.com/owner/name");
    assert_eq!(row.2, COMMIT);
    assert_eq!(row.3, ["pre-push", "ci"]);
    assert_eq!(row.4, "FAIL");
    assert_eq!(row.5, 1);
    assert_eq!(row.6, envelope());
    assert_eq!(row.7, json!([]));
    let results: Vec<(i32, String, String, String)> = sqlx::query_as(
        "select position, rule_id, kind, status from attestation_results \
         where attestation_id = $1 order by position",
    )
    .bind(id)
    .fetch_all(&pool)
    .await
    .expect("the results are stored");
    let expected = [
        (0, "format", "check", "PASS"),
        (1, "review", "review", "WARN"),
        (2, "hooks", "integrity", "NOT_RUN"),
    ];
    assert_eq!(results.len(), expected.len());
    for (stored, expected) in results.iter().zip(expected) {
        assert_eq!(
            (
                stored.0,
                stored.1.as_str(),
                stored.2.as_str(),
                stored.3.as_str()
            ),
            expected
        );
    }
}

// @verifies REQ-0005, REQ-0010, REQ-0013: optional reported fields are accepted and preserved.
#[tokio::test(flavor = "multi_thread")]
async fn optional_commit_and_agent_are_stored_as_supplied() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let validator = ingest_schema();
    let commit = COMMIT.to_uppercase();
    let agent = format!(" {} ", "é".repeat(254));
    for (commit, agent) in [
        (None, None),
        (None, Some(agent.as_str())),
        (Some(commit.as_str()), None),
        (Some(commit.as_str()), Some(agent.as_str())),
    ] {
        let mut document = envelope();
        let attestation = document["attestation"].as_object_mut().unwrap();
        if let Some(commit) = commit {
            attestation.insert("commit".to_owned(), json!(commit));
            attestation.insert("execution_points".to_owned(), json!(["check"]));
        } else {
            attestation.remove("commit");
        }
        if let Some(agent) = agent {
            attestation.insert("agent".to_owned(), json!(agent));
        }
        assert!(validator.is_valid(&document), "{document}");

        let (status, body) = ingest(address, document.to_string()).await;
        assert_eq!(status, 201);
        let stored: (Option<String>, Option<String>, Value) =
            sqlx::query_as("select commit_sha, agent, document from attestations where id = $1")
                .bind(id_of(&body))
                .fetch_one(&pool)
                .await
                .expect("read the stored fields and envelope");
        assert_eq!(
            stored,
            (
                commit.map(str::to_owned),
                agent.map(str::to_owned),
                document
            )
        );
    }
}

fn ingest_schema() -> jsonschema::Validator {
    let schema = serde_json::from_str(include_str!(
        "../why/contracts/ingest/attestation.schema.json"
    ))
    .expect("parse the ingest schema");
    jsonschema::validator_for(&schema).expect("compile the ingest schema")
}

// @verifies REQ-0011: repository and result ID bounds are enforced before storage.
#[tokio::test]
async fn validates_attestation_repository_and_result_id_bounds() {
    let postgres = migrated_postgres().await;
    let address = start_service(migrated_pool(&postgres).await).await;
    let validator = ingest_schema();
    for (field, values) in [
        (
            "/attestation/repository",
            ["é".repeat(2048), "r".repeat(2049)],
        ),
        (
            "/attestation/results/0/id",
            ["é".repeat(512), "i".repeat(513)],
        ),
    ] {
        for (value, valid) in [
            (values[0].as_str(), true),
            (values[1].as_str(), false),
            ("x", true),
            ("", false),
            ("x\0", false),
        ] {
            let mut document = envelope();
            *document.pointer_mut(field).unwrap() = json!(value);
            assert_eq!(validator.is_valid(&document), valid, "{field}");
            assert_eq!(Envelope::deserialize(&document).is_ok(), valid, "{field}");
            assert_eq!(
                ingest(address, document.to_string()).await.0,
                if valid { 201 } else { 400 },
                "{field}"
            );
        }
    }

    let mut document = envelope();
    document["attestation"]["repository"] = json!("İ".repeat(1025));
    assert!(validator.is_valid(&document));
    assert!(Envelope::deserialize(&document).is_err());
    assert_eq!(ingest(address, document.to_string()).await.0, 400);
}

// @verifies REQ-0005, REQ-0011: invalid report fields are rejected without storage.
#[tokio::test(flavor = "multi_thread")]
async fn invalid_agents_and_missing_check_commits_are_rejected() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let validator = ingest_schema();
    let mut invalid = Vec::new();
    for agent in [
        Value::Null,
        json!(42),
        json!(""),
        json!("a\0b"),
        json!("é".repeat(257)),
    ] {
        let mut document = envelope();
        document["attestation"]["agent"] = agent;
        invalid.push(document);
    }
    let mut null_commit = envelope();
    null_commit["attestation"]["commit"] = Value::Null;
    invalid.push(null_commit);
    let mut commitless_check = envelope();
    let attestation = commitless_check["attestation"].as_object_mut().unwrap();
    attestation.remove("commit");
    attestation.insert("execution_points".to_owned(), json!(["pre-push", "check"]));
    invalid.push(commitless_check);

    for document in invalid {
        assert!(!validator.is_valid(&document), "{document}");
        assert_eq!(
            ingest(address, document.to_string()).await.0,
            400,
            "{document}"
        );
    }
    assert_nothing_stored(&pool).await;
}

// @verifies REQ-0005, REQ-0010: an optional context is stored as supplied and rejected when invalid.
#[tokio::test(flavor = "multi_thread")]
async fn context_is_stored_as_supplied_and_validated() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let validator = ingest_schema();
    let stored = format!(" {} ", "é".repeat(126));
    for context in ["x", stored.as_str()] {
        let mut document = envelope();
        document["attestation"]["context"] = json!(context);
        assert!(validator.is_valid(&document), "{document}");
        let (status, body) = ingest(address, document.to_string()).await;
        assert_eq!(status, 201);
        let (value, envelope): (Option<String>, Value) =
            sqlx::query_as("select context, document from attestations where id = $1")
                .bind(id_of(&body))
                .fetch_one(&pool)
                .await
                .expect("read the stored context");
        assert_eq!(value.as_deref(), Some(context));
        assert_eq!(envelope, document);
    }
    let (status, body) = ingest(address, envelope().to_string()).await;
    assert_eq!(status, 201);
    let value: Option<String> =
        sqlx::query_scalar("select context from attestations where id = $1")
            .bind(id_of(&body))
            .fetch_one(&pool)
            .await
            .expect("read the omitted context");
    assert_eq!(value, None);

    let before: i64 = sqlx::query_scalar("select count(*) from attestations")
        .fetch_one(&pool)
        .await
        .unwrap();
    for context in [
        Value::Null,
        json!(42),
        json!(""),
        json!("a\0b"),
        json!("é".repeat(129)),
    ] {
        let mut document = envelope();
        document["attestation"]["context"] = context;
        assert!(!validator.is_valid(&document), "{document}");
        assert_eq!(
            ingest(address, document.to_string()).await.0,
            400,
            "{document}"
        );
    }
    let after: i64 = sqlx::query_scalar("select count(*) from attestations")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(before, after);
}

// @verifies REQ-0013: the complete envelope is preserved.
// @verifies REQ-0024: a result can carry an identity with or without a version and digest.
// @verifies REQ-0025: result columns preserve the supplied metadata and the run-scoped ID.
#[tokio::test(flavor = "multi_thread")]
async fn optional_rule_metadata_is_preserved_in_rows_and_the_document() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let mut versioned = rule_metadata();
    versioned["version"] = json!("2.0.1");
    let unversioned = json!({
        "source": "github.com/owner/another-ruleset",
        "path": "reviews/changes",
        "id": "changes"
    });
    let mut document = envelope();
    document["attestation"]["results"][0]["id"] = json!("import/format");
    document["attestation"]["results"][0]["rule"] = versioned.clone();
    document["attestation"]["results"][1]["rule"] = unversioned.clone();

    let (status, body) = ingest(address, document.to_string()).await;
    assert_eq!(status, 201);
    let id = id_of(&body);
    let stored_document: Value =
        sqlx::query_scalar("select document from attestations where id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .expect("read the stored document");
    assert_eq!(stored_document, document);

    let results: Vec<(String, Value)> = sqlx::query_as(
        "select rule_id, jsonb_strip_nulls(jsonb_build_object(\
         'source', rule_source, 'path', rule_path, 'id', rule_local_id, \
         'version', rule_version, 'digest', rule_digest)) \
         from attestation_results where attestation_id = $1 order by position",
    )
    .bind(id)
    .fetch_all(&pool)
    .await
    .expect("read the result metadata");
    assert_eq!(
        results,
        [
            ("import/format".to_owned(), versioned),
            ("review".to_owned(), unversioned),
            ("hooks".to_owned(), json!({})),
        ]
    );
}

// @verifies REQ-0036, REQ-0037: empty and unregistered bindings are stored as supplied.
#[tokio::test(flavor = "multi_thread")]
async fn bound_rule_sets_are_stored_with_the_attestation() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;

    let mut other_version = rule_set_binding();
    other_version["version"] = json!("1.1.3");
    other_version["execution_points"] = json!(["pre-push"]);
    for rule_sets in [json!([]), json!([rule_set_binding(), other_version])] {
        let mut document = envelope();
        document["attestation"]["rule_sets"] = rule_sets.clone();

        let (status, body) = ingest(address, document.to_string()).await;
        assert_eq!(status, 201);
        let (stored_document, stored_bindings): (Value, Value) =
            sqlx::query_as("select document, rule_sets from attestations where id = $1")
                .bind(id_of(&body))
                .fetch_one(&pool)
                .await
                .expect("read the attestation and its bindings");
        assert_eq!(stored_document, document);
        assert_eq!(stored_bindings, rule_sets);
    }
    assert_eq!(count(&pool, "rule_set_registrations").await, 0);
    assert_eq!(count(&pool, "attestation_results").await, 6);
}

// @verifies REQ-0011, REQ-0036: invalid bindings are rejected before any evidence is stored.
#[tokio::test(flavor = "multi_thread")]
async fn invalid_bound_rule_sets_are_rejected() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let mut invalid = vec![
        Value::Null,
        json!({}),
        json!([{}]),
        json!(vec![rule_set_binding(); 101]),
    ];
    for (field, value) in [
        ("source", json!("github.com:443/owner/rules")),
        ("path", json!("../rules")),
        ("id", json!("invalid id")),
        ("version", json!("02.0")),
        ("version", json!("1")),
        ("version", json!("1.2.")),
        ("version", json!("1.2.3.4")),
        ("execution_points", json!([])),
        ("execution_points", json!(vec!["ci"; 65])),
        ("execution_points", json!([""])),
        ("execution_points", json!(["ci\0"])),
        ("execution_points", json!(["a".repeat(129)])),
        ("extra", json!(true)),
    ] {
        let mut binding = rule_set_binding();
        binding[field] = value;
        invalid.push(json!([binding]));
    }

    for rule_sets in invalid {
        let mut document = envelope();
        document["attestation"]["rule_sets"] = rule_sets.clone();
        let (status, _) = ingest(address, document.to_string()).await;
        assert_eq!(status, 400, "bound Rule Sets {rule_sets}");
    }
    assert_nothing_stored(&pool).await;
}

// @verifies REQ-0011, REQ-0024: metadata outside the contract is rejected atomically.
#[tokio::test(flavor = "multi_thread")]
async fn invalid_rule_metadata_is_rejected_and_leaves_nothing_behind() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let mut invalid_rules = vec![Value::Null, json!({})];
    for field in ["source", "path", "id", "version", "digest"] {
        let mut rule = rule_metadata();
        rule.as_object_mut().expect("a rule object").remove(field);
        invalid_rules.push(rule);
    }
    for (field, max) in [("source", 256), ("path", 256), ("id", 128), ("digest", 128)] {
        for value in [String::new(), "界".repeat(max + 1), "bad\0value".to_owned()] {
            let mut rule = rule_metadata();
            rule[field] = json!(value);
            invalid_rules.push(rule);
        }
    }
    for version in [
        json!(null),
        json!(1.2),
        json!("01.2"),
        json!("1.02"),
        json!("1"),
        json!("1.2."),
        json!("1.2.3.4"),
        json!("1.2\n"),
        json!(format!("1.{}", "2".repeat(63))),
    ] {
        let mut rule = rule_metadata();
        rule["version"] = version;
        invalid_rules.push(rule);
    }
    let mut null_digest = rule_metadata();
    null_digest["digest"] = Value::Null;
    invalid_rules.push(null_digest);
    let mut unknown_field = rule_metadata();
    unknown_field["extra"] = json!(true);
    invalid_rules.push(unknown_field);

    for rule in invalid_rules {
        let mut document = envelope();
        document["attestation"]["results"][1]["rule"] = rule.clone();
        let (status, _) = ingest(address, document.to_string()).await;
        assert_eq!(status, 400, "rule metadata {rule}");
    }
    assert_nothing_stored(&pool).await;
}

// @verifies REQ-0011: an invalid body is answered with 400 and leaves nothing behind.
#[tokio::test(flavor = "multi_thread")]
async fn an_invalid_structure_is_rejected_and_leaves_nothing_behind() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;

    let mut unknown_field = envelope();
    unknown_field["attestation"]["extra"] = json!(true);
    let mut unknown_result_field = envelope();
    unknown_result_field["attestation"]["results"][0]["extra"] = json!(true);
    let mut missing_field = envelope();
    missing_field["attestation"]
        .as_object_mut()
        .expect("an object")
        .remove("repository");
    let mut wrong_type = envelope();
    wrong_type["attestation"]["schema_version"] = json!("1");
    let mut unknown_status = envelope();
    unknown_status["attestation"]["results"][0]["status"] = json!("MAYBE");
    let mut unknown_overall = envelope();
    unknown_overall["attestation"]["overall"] = json!("NOT_RUN");
    let bodies = [
        "not json".to_string(),
        "[]".to_string(),
        unknown_field.to_string(),
        unknown_result_field.to_string(),
        missing_field.to_string(),
        wrong_type.to_string(),
        unknown_status.to_string(),
        unknown_overall.to_string(),
    ];

    for body in bodies {
        let (status, _) = ingest(address, body.clone()).await;
        assert_eq!(status, 400, "{body}");
    }
    assert_nothing_stored(&pool).await;
}

// @verifies REQ-0011: a violated database constraint is answered with 400.
#[tokio::test(flavor = "multi_thread")]
async fn a_violated_constraint_is_rejected_and_leaves_nothing_behind() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let mut invalid_commit = envelope();
    invalid_commit["attestation"]["commit"] = json!("not-a-commit");

    let (status, _) = ingest(address, invalid_commit.to_string()).await;

    assert_eq!(status, 400);
    assert_nothing_stored(&pool).await;
}

// @verifies REQ-0012: nothing remains when storing the results fails.
#[tokio::test(flavor = "multi_thread")]
async fn a_failing_result_leaves_no_attestation_behind() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    sqlx::query(
        "alter table attestation_results add constraint reject_hooks check (rule_id <> 'hooks')",
    )
    .execute(&pool)
    .await
    .expect("add a constraint that rejects the last result");
    let address = start_service(pool.clone()).await;
    let mut document = envelope();
    document["attestation"]["rule_sets"] = json!([rule_set_binding()]);

    let (status, _) = ingest(address, document.to_string()).await;

    assert_eq!(status, 400);
    assert_nothing_stored(&pool).await;
}

// @verifies REQ-0014: identifiers are version 7 UUIDs that grow with every attestation.
#[tokio::test(flavor = "multi_thread")]
async fn identifiers_are_time_ordered() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool).await;

    let mut ids = Vec::new();
    for _ in 0..5 {
        let (status, body) = ingest(address, envelope().to_string()).await;
        assert_eq!(status, 201);
        ids.push(id_of(&body));
    }

    assert!(ids.iter().all(|id| id.get_version_num() == 7));
    assert!(ids.windows(2).all(|pair| pair[0] < pair[1]), "{ids:?}");
}

// @verifies REQ-0123, REQ-0124: a supplied duration, including both bounds, is stored on its result.
#[tokio::test(flavor = "multi_thread")]
async fn result_durations_are_stored_and_absent_ones_stay_unknown() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let mut document = envelope();
    document["attestation"]["results"][0]["duration_ms"] = json!(0);
    document["attestation"]["results"][1]["duration_ms"] = json!(86_400_000);

    let (status, body) = ingest(address, document.to_string()).await;
    assert_eq!(status, 201);
    let durations: Vec<Option<i32>> = sqlx::query_scalar(
        "select duration_ms from attestation_results where attestation_id = $1 order by position",
    )
    .bind(id_of(&body))
    .fetch_all(&pool)
    .await
    .expect("read the durations");
    assert_eq!(durations, [Some(0), Some(86_400_000), None]);
}

// @verifies REQ-0123: an attestation without durations stays valid and leaves them unknown.
#[tokio::test(flavor = "multi_thread")]
async fn attestations_without_durations_are_accepted() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;

    let (status, _) = ingest(address, envelope().to_string()).await;
    assert_eq!(status, 201);
    let known: i64 = sqlx::query_scalar(
        "select count(*) from attestation_results where duration_ms is not null",
    )
    .fetch_one(&pool)
    .await
    .expect("count the durations");
    assert_eq!(known, 0);
}

// @verifies REQ-0011, REQ-0123: durations outside the contract are rejected atomically.
#[tokio::test(flavor = "multi_thread")]
async fn invalid_result_durations_are_rejected_and_leave_nothing_behind() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;

    for duration in [
        json!(-1),
        json!(86_400_001),
        json!(4_294_967_296_i64),
        json!(1.5),
        json!("10"),
        json!(null),
    ] {
        let mut document = envelope();
        document["attestation"]["results"][0]["duration_ms"] = duration;
        let (status, _) = ingest(address, document.to_string()).await;
        assert_eq!(status, 400);
        assert_nothing_stored(&pool).await;
    }
}

// @verifies REQ-0146: the address of the CI run is optional, stored with the attestation, and any
// other value than an absolute https address of at most 2,048 characters is refused.
#[tokio::test]
async fn ingest_stores_an_optional_ci_run_address() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let prefix = "https://ci.example/runs/";
    let longest = format!("{prefix}{}", "1".repeat(2048 - prefix.len()));
    for invalid in [
        json!(""),
        json!("http://ci.example/runs/1"),
        json!("https://"),
        json!("https:///runs/1"),
        json!("ci.example/runs/1"),
        json!("https://ci.example/runs/1 2"),
        json!("https://ci.example/runs/\u{0}"),
        json!(format!("{longest}1")),
        json!(null),
        json!(42),
    ] {
        let mut body = envelope();
        body["ci_run_url"] = invalid.clone();
        let (status, _) = ingest(address, body.to_string()).await;
        assert_eq!(status, 400, "{invalid}");
        assert_nothing_stored(&pool).await;
    }

    let (status, without) = ingest(address, envelope().to_string()).await;
    assert_eq!(status, 201);
    let mut body = envelope();
    body["ci_run_url"] = json!(longest);
    let (status, with) = ingest(address, body.to_string()).await;
    assert_eq!(status, 201);
    let stored: Vec<(Uuid, Option<String>)> =
        sqlx::query_as("select id, ci_run_url from attestations order by id")
            .fetch_all(&pool)
            .await
            .expect("read the addresses");
    assert_eq!(
        stored,
        [(id_of(&without), None), (id_of(&with), Some(longest))]
    );
}

fn commit_link() -> Value {
    json!({
        "repository": "github.com/owner/name", "commit": COMMIT, "sender": "ci",
        "run_ids": ["0192f0a0-0000-7000-8000-000000000001"]
    })
}

fn delivered(mut body: Value, received_at: DateTime<Utc>, delivery_id: Uuid) -> String {
    body["received_at"] = json!(received_at);
    body["delivery_id"] = json!(delivery_id.to_string());
    body.to_string()
}

fn minutes_ago(minutes: i64) -> DateTime<Utc> {
    Utc::now().trunc_subsecs(6) - TimeDelta::minutes(minutes)
}

// @verifies REQ-0183: the receipt time of the gateway is the one of the stored attestation and push record, and a commit link accepts it.
#[tokio::test(flavor = "multi_thread")]
async fn a_delivery_keeps_the_receipt_time_of_the_gateway() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let received_at = minutes_ago(90);

    let (status, body) = ingest(
        address,
        delivered(envelope(), received_at, Uuid::from_u128(1)),
    )
    .await;
    assert_eq!(status, 201, "{body}");
    let push = delivered(push_record(), received_at, Uuid::from_u128(1));
    assert_eq!(send_push(address, push).await, (201, String::new()));
    let link = delivered(commit_link(), received_at, Uuid::from_u128(1));
    let linked = tokio::task::spawn_blocking(move || post(address, "/v1/commit-links", &link))
        .await
        .expect("the request finishes");
    assert_eq!(linked, (201, String::new()));

    let stored: Vec<DateTime<Utc>> = sqlx::query_scalar(
        "select received_at from attestations union all select received_at from pushes",
    )
    .fetch_all(&pool)
    .await
    .expect("read the receipt times");
    assert_eq!(stored, [received_at, received_at]);
}

// @verifies REQ-0014: an attestation that arrives late sorts by its receipt time.
#[tokio::test(flavor = "multi_thread")]
async fn a_late_attestation_gets_an_identifier_of_its_receipt_time() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool).await;

    let mut ids = Vec::new();
    for (minutes, delivery) in [(30, 1), (90, 2), (60, 3)] {
        let body = delivered(envelope(), minutes_ago(minutes), Uuid::from_u128(delivery));
        let (status, body) = ingest(address, body).await;
        assert_eq!(status, 201, "{body}");
        ids.push(id_of(&body));
    }

    assert!(ids.iter().all(|id| id.get_version_num() == 7));
    assert!(ids[1] < ids[2] && ids[2] < ids[0], "{ids:?}");
}

// @verifies REQ-0183: a receipt time outside the bounds or format and a malformed delivery ID are refused.
#[tokio::test(flavor = "multi_thread")]
async fn invalid_delivery_fields_are_rejected_without_storing_anything() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;

    for (field, value) in [
        ("received_at", json!(minutes_ago(24 * 60 + 1))),
        ("received_at", json!(minutes_ago(-6))),
        ("received_at", json!(minutes_ago(1).timestamp())),
        ("received_at", json!(null)),
        ("delivery_id", json!("01920000000070008000000000000001")),
        ("delivery_id", json!(null)),
    ] {
        for (route, document) in [
            ("/v1/attestations", envelope()),
            ("/v1/pushes", push_record()),
            ("/v1/commit-links", commit_link()),
        ] {
            let mut document = document;
            document[field] = value.clone();
            let body = document.to_string();
            let (status, _) = tokio::task::spawn_blocking(move || post(address, route, &body))
                .await
                .expect("the request finishes");
            assert_eq!(status, 400, "{route} {field} {value}");
        }
    }
    assert_nothing_stored(&pool).await;
    assert_no_push_stored(&pool).await;
}

// @verifies REQ-0183: the contract schemas accept the delivery fields in the format that the ledger accepts.
#[test]
fn the_schemas_describe_the_delivery_fields() {
    let link_schema = serde_json::from_str(include_str!(
        "../why/contracts/ingest/commit-link.schema.json"
    ))
    .expect("parse the commit link schema");
    let link_schema = jsonschema::validator_for(&link_schema).expect("compile the schema");
    for (schema, document) in [
        (ingest_schema(), envelope()),
        (push_schema(), push_record()),
        (link_schema, commit_link()),
    ] {
        for (field, value, valid) in [
            ("received_at", json!("2026-12-25T10:00:00Z"), true),
            ("received_at", json!("2026-12-25T10:00:00.123456Z"), true),
            ("received_at", json!("2026-12-25T10:00:00+00:00"), false),
            ("received_at", json!(null), false),
            ("delivery_id", json!(Uuid::from_u128(1).to_string()), true),
            ("delivery_id", json!("1"), false),
            ("delivery_id", json!(null), false),
        ] {
            let mut document = document.clone();
            document[field] = value.clone();
            assert_eq!(schema.is_valid(&document), valid, "{field} {value}");
        }
    }
}

// @verifies REQ-0183: a repeated delivery changes nothing and gets the answer of the first one, one after the other and at the same time.
#[tokio::test(flavor = "multi_thread")]
async fn a_repeated_delivery_is_stored_once() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;

    let attestation = delivered(envelope(), minutes_ago(10), Uuid::from_u128(1));
    let (first, second) = tokio::join!(
        ingest(address, attestation.clone()),
        ingest(address, attestation.clone())
    );
    let mut statuses = [first.0, second.0];
    statuses.sort_unstable();
    assert_eq!(statuses, [200, 201]);
    assert_eq!(first.1, second.1);
    assert_eq!(ingest(address, attestation).await, (200, first.1));
    assert_eq!(count(&pool, "attestations").await, 1);
    assert_eq!(count(&pool, "attestation_results").await, 3);

    let push = delivered(push_record(), minutes_ago(10), Uuid::from_u128(1));
    let (first, second) = tokio::join!(
        send_push(address, push.clone()),
        send_push(address, push.clone())
    );
    let mut answers = [first, second];
    answers.sort_unstable();
    assert_eq!(answers, [(200, String::new()), (201, String::new())]);
    assert_eq!(send_push(address, push).await, (200, String::new()));
    assert_eq!(count(&pool, "pushes").await, 1);
    assert_eq!(count(&pool, "push_commits").await, 2);
    assert_eq!(count(&pool, "commit_links").await, 3);
}
