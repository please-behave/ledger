mod support {
    pub mod http_post;
    pub mod http_response;
    pub mod migrated;
    pub mod postgres;
}

use ledger::http;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::net::SocketAddr;
use support::http_post::post;
use support::migrated::{migrated_pool, migrated_postgres};
use tokio::net::TcpListener;

const PATH: &str = "/v1/facts/platform-syncs";
const FIRST: &str = "2026-11-26T10:00:00Z";
const SECOND: &str = "2026-11-26T10:05:00Z";
const THIRD: &str = "2026-11-26T10:10:00Z";
const FOURTH: &str = "2026-11-26T10:15:00Z";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const OTHER_COMMIT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn repository(name: &str) -> Value {
    json!({
        "name": name,
        "default_branch": "main",
        "archived": false,
        "fork": false,
        "last_activity_at": FIRST
    })
}

fn head(name: &str, commit: &str, observed_at: &str) -> Value {
    json!({
        "name": name,
        "branch": "main",
        "commit_sha": commit,
        "committed_at": "2026-11-25T00:00:00Z",
        "observed_at": observed_at
    })
}

fn sync(scope: &str, completed_at: &str, inventory: &[Value], heads: &[Value]) -> Value {
    json!({
        "sender": "github-collector",
        "platform": "github",
        "host": "GitHub.COM",
        "scope": scope,
        "completed_at": completed_at,
        "inventory": inventory,
        "heads": heads
    })
}

async fn start_service(pool: PgPool) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(http::run(listener, pool));
    address
}

async fn submit(address: SocketAddr, body: String) -> (u16, String) {
    tokio::task::spawn_blocking(move || post(address, PATH, &body))
        .await
        .expect("the request finishes")
}

async fn report(address: SocketAddr, snapshot: &Value) {
    let (status, body) = submit(address, snapshot.to_string()).await;
    assert_eq!(status, 204);
    assert_eq!(body, "");
}

async fn counts(pool: &PgPool) -> (i64, i64, i64) {
    sqlx::query_as(
        "select (select count(*) from repository_inventory),
                (select count(*) from repository_head_observations),
                (select count(*) from collector_heartbeats)",
    )
    .fetch_one(pool)
    .await
    .expect("count facts")
}

// @verifies REQ-0057, REQ-0058: retries preserve facts, while new snapshots reconcile inventory.
#[tokio::test]
async fn reconciles_inventory_and_records_each_head_observation_once() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;

    let first = sync(
        "Owner/*",
        FIRST,
        &[repository("Name"), repository("Other")],
        &[head("NAME", &COMMIT.to_ascii_uppercase(), FIRST)],
    );
    tokio::join!(report(address, &first), report(address, &first));
    assert_eq!(counts(&pool).await, (2, 1, 1));
    let original_receipt: String =
        sqlx::query_scalar("select received_at::text from repository_head_observations")
            .fetch_one(&pool)
            .await
            .expect("get the original receipt time");

    let mut changed = repository("name");
    changed["archived"] = json!(true);
    changed["fork"] = json!(true);
    changed["last_activity_at"] = json!(SECOND);
    let next = sync(
        "owner/*",
        SECOND,
        &[changed.clone()],
        &[head("name", OTHER_COMMIT, SECOND)],
    );
    report(address, &next).await;
    report(address, &next).await;
    let unchanged = sync(
        "owner/*",
        THIRD,
        &[changed],
        &[head("name", OTHER_COMMIT, THIRD)],
    );
    report(address, &unchanged).await;
    assert_eq!(counts(&pool).await, (2, 2, 1));

    let attestation = json!({
        "sender": "ci",
        "attestation": {
            "schema_version": 1,
            "repository": "github.com/owner/name",
            "commit": COMMIT,
            "execution_points": ["pre-push"],
            "overall": "PASS",
            "results": [{"id": "format", "kind": "check", "status": "PASS"}]
        }
    });
    assert_eq!(
        tokio::task::spawn_blocking(move || {
            post(address, "/v1/attestations", &attestation.to_string())
        })
        .await
        .expect("the attestation submission finishes")
        .0,
        201
    );
    let inventory_matches: bool = sqlx::query_scalar(
        "select i.archived and i.fork and i.first_seen_at = $1::text::timestamptz
             and i.last_activity_at = $2::text::timestamptz
             and i.last_seen_at = $3::text::timestamptz and i.sender = 'github-collector'
         from repository_inventory i join attestations a using (repository_id)
         where i.platform = 'github'",
    )
    .bind(FIRST)
    .bind(SECOND)
    .bind(THIRD)
    .fetch_one(&pool)
    .await
    .expect("join inventory to evidence");
    assert!(inventory_matches);

    let omitted_once: bool = sqlx::query_scalar(
        "select gone_at = $1::text::timestamptz and gone_sender = 'github-collector'
         from repository_inventory where name = 'other'",
    )
    .bind(SECOND)
    .fetch_one(&pool)
    .await
    .expect("the omitted repository remains stored");
    assert!(omitted_once);

    let returned = sync(
        "owner/*",
        FOURTH,
        &[repository("name"), repository("other")],
        &[head("name", COMMIT, FOURTH)],
    );
    report(address, &returned).await;
    report(address, &next).await;
    let restored: bool = sqlx::query_scalar(
        "select gone_at is null and gone_sender is null and first_seen_at = $1::text::timestamptz
             and last_seen_at = $2::text::timestamptz
         from repository_inventory where name = 'other'",
    )
    .bind(FIRST)
    .bind(FOURTH)
    .fetch_one(&pool)
    .await
    .expect("read the restored repository");
    assert!(restored);

    let heartbeat_current: bool = sqlx::query_scalar(
        "select completed_at = $1::text::timestamptz and sender = 'github-collector'
             and platform = 'github' and host = 'github.com' and scope = 'owner/*'
         from collector_heartbeats",
    )
    .bind(FOURTH)
    .fetch_one(&pool)
    .await
    .expect("read the current heartbeat");
    assert!(heartbeat_current);
    let heads: Vec<(String, bool)> = sqlx::query_as(
        "select commit_sha, received_at::text = $1 from repository_head_observations
         where repository = 'github.com/owner/name' and branch = 'main'
           and committed_at = '2026-11-25T00:00:00Z' and sender = 'github-collector'
         order by observed_at",
    )
    .bind(original_receipt)
    .fetch_all(&pool)
    .await
    .expect("read head observations and their receipt times");
    assert_eq!(
        heads,
        [
            (COMMIT.into(), true),
            (OTHER_COMMIT.into(), false),
            (COMMIT.into(), false)
        ]
    );
    assert_eq!(counts(&pool).await, (2, 3, 1));
}

// @verifies REQ-0058: use the predecessor in observation time, preserving stored successors.
#[tokio::test]
async fn deduplicates_late_heads_across_overlapping_scopes() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;

    for (scope, completed_at, observed_at, commit) in [
        ("owner/*", FIRST, FIRST, COMMIT),
        ("owner/name", SECOND, SECOND, COMMIT),
        ("owner/*", FOURTH, FOURTH, OTHER_COMMIT),
        ("owner/name", THIRD, THIRD, COMMIT),
    ] {
        let snapshot = sync(
            scope,
            completed_at,
            &[repository("name")],
            &[head("name", commit, observed_at)],
        );
        report(address, &snapshot).await;
    }
    assert_eq!(counts(&pool).await, (1, 2, 2));

    let late_change = sync(
        "owner/name",
        FOURTH,
        &[repository("name")],
        &[head("name", OTHER_COMMIT, THIRD)],
    );
    report(address, &late_change).await;
    let heads: Vec<(String, bool)> = sqlx::query_as(
        "select commit_sha, observed_at = $1::text::timestamptz
         from repository_head_observations order by observed_at",
    )
    .bind(THIRD)
    .fetch_all(&pool)
    .await
    .expect("read the head history after the late change");
    assert_eq!(
        heads,
        [
            (COMMIT.into(), false),
            (OTHER_COMMIT.into(), true),
            (OTHER_COMMIT.into(), false)
        ]
    );
}

// @verifies REQ-0057, REQ-0058: a scope affects only the repositories it covers.
#[tokio::test]
async fn reconciles_overlapping_scopes_by_completion_time() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;
    let initial = sync("owner/*", THIRD, &[repository("name")], &[]);
    let mut other_host = initial.clone();
    other_host["host"] = json!("git.example.org");
    report(address, &other_host).await;
    let mut other_platform = initial.clone();
    other_platform["platform"] = json!("another-platform");
    other_platform["host"] = json!("code.example.org");
    report(address, &other_platform).await;
    report(address, &initial).await;

    let old_head = head("late", COMMIT, FIRST);
    let late = sync(
        "owner/late",
        FIRST,
        &[repository("late")],
        std::slice::from_ref(&old_head),
    );
    report(address, &late).await;
    let marked_gone: bool = sqlx::query_scalar(
        "select gone_at = $1::text::timestamptz from repository_inventory
         where platform = 'github' and host = 'github.com' and name = 'late'",
    )
    .bind(THIRD)
    .fetch_one(&pool)
    .await
    .expect("read the inventory introduced by a late report");
    assert!(marked_gone);

    let found = sync("owner/late", FOURTH, &[repository("late")], &[old_head]);
    report(address, &found).await;
    report(address, &sync("owner/name", FOURTH, &[], &[])).await;
    let gone: Vec<(String, String, String)> = sqlx::query_as(
        "select platform, host, name from repository_inventory where gone_at is not null",
    )
    .fetch_all(&pool)
    .await
    .expect("read omissions");
    assert_eq!(
        gone,
        [("github".into(), "github.com".into(), "name".into())]
    );
    assert_eq!(counts(&pool).await, (4, 1, 5));
}

// @verifies REQ-0056: invalid payloads leave every fact untouched.
// @verifies REQ-0058: a head of a repository missing from the inventory or on another branch than
// its entry's default branch rejects the sync.
#[tokio::test]
async fn rejects_invalid_platform_syncs() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;
    let mut entry = repository("name");
    entry["last_activity_at"] = Value::Null;
    let snapshot = sync(
        "owner/name",
        FIRST,
        &[entry],
        &[head("name", COMMIT, FIRST)],
    );
    let mut invalid = vec![
        ("/scope", json!("owner/*/name")),
        ("/scope", json!("owner/..")),
        ("/scope", json!("other/unknown")),
        ("/sender", json!("")),
        ("/host", json!("github.com:443")),
        ("/platform", json!("GitHub")),
        ("/completed_at", json!("2026-02-31T10:00:00Z")),
        ("/inventory/0/fork", json!("false")),
        ("/inventory/0/name", json!("../name")),
        ("/heads/0/name", json!("unlisted")),
        ("/heads/0/branch", json!("other")),
        ("/heads/0/commit_sha", json!("abc123")),
        ("/heads/0/observed_at", json!(SECOND)),
    ];
    let mut duplicate_entry = repository("NAME");
    duplicate_entry["archived"] = json!(true);
    invalid.push(("/inventory", json!([repository("name"), duplicate_entry])));
    invalid.push((
        "/heads",
        json!([
            head("name", COMMIT, FIRST),
            head("NAME", OTHER_COMMIT, FIRST)
        ]),
    ));
    for (pointer, value) in invalid {
        let mut report = snapshot.clone();
        *report.pointer_mut(pointer).expect("field exists") = value;
        assert_eq!(
            submit(address, report.to_string()).await.0,
            400,
            "{pointer}"
        );
    }
    let timestamp_fields = [
        "/completed_at",
        "/inventory/0/last_activity_at",
        "/heads/0/committed_at",
        "/heads/0/observed_at",
    ];
    for pointer in timestamp_fields {
        for timestamp in [
            "2026-11-26T10:00:00+00:00",
            "2026-11-26T11:00:00+01:00",
            "2026-11-26T09:00:00-01:00",
            "2026-11-26T10:00:00z",
            "2026-11-26T09:59:59.1234567Z",
        ] {
            let mut invalid = snapshot.clone();
            *invalid.pointer_mut(pointer).expect("field exists") = json!(timestamp);
            assert_eq!(
                submit(address, invalid.to_string()).await.0,
                400,
                "{pointer} accepted {timestamp}"
            );
        }
    }
    let duplicate_key = snapshot
        .to_string()
        .replacen('{', r#"{"sender":"other","#, 1);
    assert_eq!(submit(address, duplicate_key).await.0, 400);
    let mut unknown_field = snapshot.clone();
    unknown_field["heads"][0]["received_at"] = json!(FIRST);
    assert_eq!(submit(address, unknown_field.to_string()).await.0, 400);
    assert_eq!(counts(&pool).await, (0, 0, 0));
    report(address, &snapshot).await;
    assert_eq!(counts(&pool).await, (1, 1, 1));

    let mut precise = snapshot;
    for pointer in timestamp_fields {
        *precise.pointer_mut(pointer).expect("field exists") = json!("2026-11-26T10:00:00.123456Z");
    }
    report(address, &precise).await;
}

// @verifies REQ-0056: a storage failure rolls back the entire sync and allows retry.
#[tokio::test]
async fn rolls_back_inventory_and_heartbeat_if_head_storage_fails() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;
    sqlx::query(
        "alter table repository_head_observations add constraint test_reject_head check (false)",
    )
    .execute(&pool)
    .await
    .expect("simulate a database error after inventory storage");
    let snapshot = sync(
        "owner/*",
        FIRST,
        &[repository("name")],
        &[head("name", COMMIT, FIRST)],
    );
    assert_eq!(submit(address, snapshot.to_string()).await.0, 500);
    assert_eq!(counts(&pool).await, (0, 0, 0));
    sqlx::query("alter table repository_head_observations drop constraint test_reject_head")
        .execute(&pool)
        .await
        .expect("allow head storage again");
    report(address, &snapshot).await;
    assert_eq!(counts(&pool).await, (1, 1, 1));
}

fn with_access(name: &str, coverage: &str, read_at: &str, users: &[Value]) -> Value {
    let mut entry = repository(name);
    entry["access"] = json!({ "coverage": coverage, "read_at": read_at, "users": users });
    entry
}

fn user(id: i64, permission: &str, administrator: bool) -> Value {
    json!({ "id": id, "permission": permission, "administrator": administrator })
}

async fn stored_access(pool: &PgPool, name: &str) -> (Option<(String, String)>, Vec<i64>) {
    let read =
        sqlx::query_as("select coverage, read_at::text
             from repository_access join repository_inventory using (repository_id) where name = $1")
            .bind(name)
            .fetch_optional(pool)
            .await
            .expect("read the access metadata");
    let users = sqlx::query_scalar(
        "select user_id from repository_access_users join repository_inventory using (repository_id)
         where name = $1 order by user_id",
    )
    .bind(name)
    .fetch_all(pool)
    .await
    .expect("read the access users");
    (read, users)
}

// @verifies REQ-0077: access is stored, replaced as a whole, kept when omitted and cleared when empty.
#[tokio::test]
async fn stores_replaces_keeps_and_clears_repository_access() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;
    let scope = "owner/*";

    let first = with_access(
        "name",
        "all",
        FIRST,
        &[user(1, "admin", true), user(2, "pull", false)],
    );
    report(
        address,
        &sync(scope, FIRST, &[first, repository("other")], &[]),
    )
    .await;
    let (read, users) = stored_access(&pool, "name").await;
    assert_eq!(read.expect("stored").0, "all");
    assert_eq!(users, [1, 2]);
    assert_eq!(stored_access(&pool, "other").await, (None, vec![]));

    let omitted = sync(
        scope,
        SECOND,
        &[repository("name"), repository("other")],
        &[],
    );
    report(address, &omitted).await;
    assert_eq!(stored_access(&pool, "name").await.1, [1, 2]);

    let replacement = with_access("name", "administrators", THIRD, &[user(3, "admin", true)]);
    report(address, &sync(scope, THIRD, &[replacement], &[])).await;
    let (read, users) = stored_access(&pool, "name").await;
    assert_eq!(read.expect("stored").0, "administrators");
    assert_eq!(users, [3]);

    let stale = with_access("name", "all", SECOND, &[user(9, "push", false)]);
    report(address, &sync(scope, FOURTH, &[stale], &[])).await;
    assert_eq!(stored_access(&pool, "name").await.1, [3]);

    let empty = with_access("name", "all", FOURTH, &[]);
    let later = "2026-11-26T10:20:00Z";
    report(address, &sync(scope, later, &[empty], &[])).await;
    let (read, users) = stored_access(&pool, "name").await;
    assert_eq!(read.expect("the read stays recorded").0, "all");
    assert_eq!(users, Vec::<i64>::new());
}

// @verifies REQ-0077: invalid access is rejected like other invalid syncs and nothing is stored.
#[tokio::test]
async fn rejects_invalid_repository_access() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;
    let valid = with_access("name", "all", FIRST, &[user(1, "admin", true)]);
    let snapshot = sync("owner/name", FIRST, &[valid], &[]);
    let invalid = [
        ("/inventory/0/access/users/0/id", json!(1.5)),
        ("/inventory/0/access/users/0/id", json!("1")),
        ("/inventory/0/access/users/0/id", json!(0)),
        ("/inventory/0/access/users/0/id", json!(-1)),
        ("/inventory/0/access/users/0/permission", json!("owner")),
        ("/inventory/0/access/users/0/administrator", json!("true")),
        ("/inventory/0/access/coverage", json!("some")),
        ("/inventory/0/access/read_at", json!(SECOND)),
        (
            "/inventory/0/access/read_at",
            json!("2026-11-26T10:00:00+00:00"),
        ),
        (
            "/inventory/0/access/users",
            json!([user(1, "pull", false), user(1, "admin", true)]),
        ),
    ];
    for (pointer, value) in invalid {
        let mut report = snapshot.clone();
        *report.pointer_mut(pointer).expect("field exists") = value;
        assert_eq!(
            submit(address, report.to_string()).await.0,
            400,
            "{pointer}"
        );
    }
    assert_eq!(counts(&pool).await, (0, 0, 0));
    report(address, &snapshot).await;
    assert_eq!(stored_access(&pool, "name").await.1, [1]);
}

// @verifies REQ-0077: a storage failure rolls back the access with the rest of the sync.
#[tokio::test]
async fn rolls_back_access_with_the_rest_of_the_sync() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;
    sqlx::query(
        "alter table repository_head_observations add constraint test_reject_head check (false)",
    )
    .execute(&pool)
    .await
    .expect("simulate a database error after access storage");
    let entry = with_access("name", "all", FIRST, &[user(1, "admin", true)]);
    let snapshot = sync("owner/*", FIRST, &[entry], &[head("name", COMMIT, FIRST)]);
    assert_eq!(submit(address, snapshot.to_string()).await.0, 500);
    assert_eq!(stored_access(&pool, "name").await, (None, vec![]));
    assert_eq!(counts(&pool).await, (0, 0, 0));
}

async fn stored_public(pool: &PgPool, name: &str) -> Option<bool> {
    sqlx::query_scalar("select public from repository_inventory where name = $1")
        .bind(name)
        .fetch_one(pool)
        .await
        .expect("read the stored visibility")
}

fn with_public(name: &str, public: bool) -> Value {
    let mut entry = repository(name);
    entry["public"] = json!(public);
    entry
}

// @verifies REQ-0081: visibility is stored, replaced by a newer report and kept when omitted.
#[tokio::test]
async fn stores_replaces_and_keeps_repository_visibility() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;
    let scope = "owner/*";

    let first = sync(
        scope,
        FIRST,
        &[with_public("open", true), repository("unknown")],
        &[],
    );
    report(address, &first).await;
    assert_eq!(stored_public(&pool, "open").await, Some(true));
    assert_eq!(stored_public(&pool, "unknown").await, None);

    let omitted = sync(
        scope,
        SECOND,
        &[repository("open"), repository("unknown")],
        &[],
    );
    report(address, &omitted).await;
    assert_eq!(stored_public(&pool, "open").await, Some(true));

    let replacement = sync(
        scope,
        THIRD,
        &[with_public("open", false), with_public("unknown", true)],
        &[],
    );
    report(address, &replacement).await;
    assert_eq!(stored_public(&pool, "open").await, Some(false));
    assert_eq!(stored_public(&pool, "unknown").await, Some(true));
}

// @verifies REQ-0081: a value that is not a boolean is rejected like any other invalid sync.
#[tokio::test]
async fn rejects_invalid_repository_visibility() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;
    let snapshot = sync("owner/name", FIRST, &[with_public("name", true)], &[]);
    for value in [json!("true"), json!(1), json!(null)] {
        let mut report = snapshot.clone();
        report["inventory"][0]["public"] = value;
        assert_eq!(submit(address, report.to_string()).await.0, 400);
    }
    assert_eq!(counts(&pool).await, (0, 0, 0));
    report(address, &snapshot).await;
    assert_eq!(stored_public(&pool, "name").await, Some(true));
}

// @verifies REQ-0187: the number of a repository is stored, replaced by a newer report and kept when omitted, and an invalid one is rejected.
#[tokio::test]
async fn stores_replaces_and_keeps_the_number_of_a_repository() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;
    let numbered = |number: Value| {
        let mut entry = repository("name");
        entry["platform_id"] = number;
        entry
    };
    for value in [json!("7"), json!(0), json!(1.5), json!(null)] {
        let invalid = sync("owner/name", FIRST, &[numbered(value)], &[]);
        assert_eq!(submit(address, invalid.to_string()).await.0, 400);
    }
    for (completed_at, entry, stored) in [
        (FIRST, numbered(json!(7)), 7),
        (SECOND, repository("name"), 7),
        (THIRD, numbered(json!(8)), 8),
    ] {
        report(address, &sync("owner/name", completed_at, &[entry], &[])).await;
        let number: Option<i64> = sqlx::query_scalar(
            "select platform_id from repositories join repository_names on repository_id = id
                 where repository_names.name = 'github.com/owner/name'",
        )
        .fetch_one(&pool)
        .await
        .expect("read the stored number");
        assert_eq!(number, Some(stored));
    }
}

async fn stored_ownership_file(pool: &PgPool, name: &str) -> Option<String> {
    sqlx::query_scalar("select ownership_file from repository_inventory where name = $1")
        .bind(name)
        .fetch_one(pool)
        .await
        .expect("read the stored ownership file")
}

fn with_ownership_file(name: &str, path: Value) -> Value {
    let mut entry = repository(name);
    entry["ownership_file"] = path;
    entry
}

// @verifies REQ-0139: the ownership file is stored, replaced by a newer report, cleared by null,
// kept when omitted and not touched by an older sighting.
#[tokio::test]
async fn stores_replaces_clears_and_keeps_the_ownership_file() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;
    let scope = "owner/*";
    let accepted = [".github/CODEOWNERS", "CODEOWNERS", "docs/CODEOWNERS"];

    let first = sync(
        scope,
        FIRST,
        &[
            with_ownership_file("github", json!(accepted[0])),
            with_ownership_file("root", json!(accepted[1])),
            with_ownership_file("docs", json!(accepted[2])),
            with_ownership_file("none", json!(null)),
            repository("unreported"),
        ],
        &[],
    );
    report(address, &first).await;
    for (name, expected) in [
        ("github", Some(accepted[0])),
        ("root", Some(accepted[1])),
        ("docs", Some(accepted[2])),
        ("none", None),
        ("unreported", None),
    ] {
        assert_eq!(
            stored_ownership_file(&pool, name).await.as_deref(),
            expected,
            "{name}"
        );
    }

    let omitted = sync(
        scope,
        SECOND,
        &[repository("github"), repository("root"), repository("docs")],
        &[],
    );
    report(address, &omitted).await;
    assert_eq!(
        stored_ownership_file(&pool, "github").await.as_deref(),
        Some(accepted[0])
    );

    let replacement = sync(
        scope,
        THIRD,
        &[
            with_ownership_file("github", json!(accepted[1])),
            with_ownership_file("root", json!(null)),
            with_ownership_file("unreported", json!(accepted[2])),
            repository("docs"),
        ],
        &[],
    );
    report(address, &replacement).await;
    assert_eq!(
        stored_ownership_file(&pool, "github").await.as_deref(),
        Some(accepted[1])
    );
    assert_eq!(stored_ownership_file(&pool, "root").await, None);
    assert_eq!(
        stored_ownership_file(&pool, "unreported").await.as_deref(),
        Some(accepted[2])
    );
    assert_eq!(
        stored_ownership_file(&pool, "docs").await.as_deref(),
        Some(accepted[2])
    );

    let older = sync(
        scope,
        SECOND,
        &[with_ownership_file("github", json!(accepted[0]))],
        &[],
    );
    report(address, &older).await;
    assert_eq!(
        stored_ownership_file(&pool, "github").await.as_deref(),
        Some(accepted[1])
    );
}

// @verifies REQ-0139: any other path, an empty string and any other type are rejected.
#[tokio::test]
async fn rejects_invalid_ownership_files() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;
    let snapshot = sync(
        "owner/name",
        FIRST,
        &[with_ownership_file("name", json!("CODEOWNERS"))],
        &[],
    );
    for value in [
        json!(""),
        json!("OWNERS"),
        json!("codeowners"),
        json!("/CODEOWNERS"),
        json!("src/CODEOWNERS"),
        json!(".github/CODEOWNERS "),
        json!(true),
        json!(1),
        json!(["CODEOWNERS"]),
    ] {
        let mut report = snapshot.clone();
        report["inventory"][0]["ownership_file"] = value.clone();
        assert_eq!(submit(address, report.to_string()).await.0, 400, "{value}");
    }
    assert_eq!(counts(&pool).await, (0, 0, 0));
    report(address, &snapshot).await;
    assert_eq!(
        stored_ownership_file(&pool, "name").await.as_deref(),
        Some("CODEOWNERS")
    );
}

// @verifies REQ-0057, REQ-0058: a newer sighting replaces the stored default branch, an older one
// leaves it, and heads are accepted on the default branch the same sync reports.
#[tokio::test]
async fn a_newer_sighting_replaces_the_default_branch() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let address = start_service(pool.clone()).await;
    let default_branch = || async {
        sqlx::query_scalar::<_, String>("select default_branch from repository_inventory")
            .fetch_one(&pool)
            .await
            .expect("read the default branch")
    };
    report(
        address,
        &sync(
            "owner/*",
            FIRST,
            &[repository("name")],
            &[head("name", COMMIT, FIRST)],
        ),
    )
    .await;
    assert_eq!(default_branch().await, "main");

    let mut renamed = repository("name");
    renamed["default_branch"] = json!("trunk");
    let mut trunk_head = head("name", OTHER_COMMIT, THIRD);
    trunk_head["branch"] = json!("trunk");
    report(address, &sync("owner/*", THIRD, &[renamed], &[trunk_head])).await;
    assert_eq!(default_branch().await, "trunk");

    report(
        address,
        &sync("owner/*", SECOND, &[repository("name")], &[]),
    )
    .await;
    assert_eq!(default_branch().await, "trunk");
    let branches: Vec<String> =
        sqlx::query_scalar("select branch from repository_head_observations order by observed_at")
            .fetch_all(&pool)
            .await
            .expect("read the head branches");
    assert_eq!(branches, ["main", "trunk"]);
}
