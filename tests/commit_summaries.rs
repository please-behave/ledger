mod support {
    pub mod http_get;
    pub mod http_get_as;
    pub mod http_post;
    pub mod http_response;
    pub mod migrated;
    pub mod open_repositories;
    pub mod postgres;
}

use ledger::config::OverviewConfig;
use ledger::{backfill, http, repository_days};
use serde_json::{Value, json};
use sqlx::PgPool;
use sqlx::types::chrono::{DateTime, Utc};
use std::net::SocketAddr;
use support::http_get::get;
use support::http_post::post;
use support::migrated::{migrated_pool, migrated_postgres};
use support::open_repositories::open_repositories;
use tokio::net::TcpListener;

const REPOSITORY: &str = "github.com/owner/name";
const SENDER: &str = "developer";
const FIRST: &str = "1111111111111111111111111111111111111111";
const SECOND: &str = "2222222222222222222222222222222222222222";
const THIRD: &str = "3333333333333333333333333333333333333333";
const RUN_A: &str = "0190a000-0000-7000-8000-00000000000a";
const RUN_B: &str = "0190a000-0000-7000-8000-00000000000b";
const RUN_C: &str = "0190a000-0000-7000-8000-00000000000c";
const RULES: &str = "github.com/team/rules";

type Times = (Option<DateTime<Utc>>, Option<DateTime<Utc>>);
type Summary = (String, Option<DateTime<Utc>>, Option<DateTime<Utc>>);
type Runs = (String, String, i64, i64);
type Seen = (String, String, DateTime<Utc>, DateTime<Utc>);

async fn start_open_service(pool: PgPool) -> SocketAddr {
    open_repositories(&pool).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(http::run(listener, pool));
    address
}

async fn send(address: SocketAddr, route: &'static str, body: Value) -> String {
    let body = body.to_string();
    let (status, body) = tokio::task::spawn_blocking(move || post(address, route, &body))
        .await
        .expect("the request finishes");
    assert!(status == 200 || status == 201, "{route}: {status} {body}");
    body
}

async fn run(address: SocketAddr, run_id: &str, points: &[&str], overall: &str) {
    send(
        address,
        "/v1/attestations",
        json!({
            "sender": SENDER,
            "attestation": {
                "schema_version": 1, "repository": REPOSITORY, "run_id": run_id,
                "execution_points": points, "overall": overall, "results": []
            }
        }),
    )
    .await;
}

async fn check(address: SocketAddr, commit: &str, bindings: Value) -> String {
    let body = send(
        address,
        "/v1/attestations",
        json!({
            "sender": "ci",
            "attestation": {
                "schema_version": 1, "repository": REPOSITORY, "commit": commit,
                "execution_points": ["check"], "overall": "PASS", "results": [],
                "rule_sets": bindings
            }
        }),
    )
    .await;
    serde_json::from_str::<Value>(&body).expect("a JSON body")["id"]
        .as_str()
        .expect("the id")
        .to_owned()
}

async fn push(address: SocketAddr, commits: &[(&str, &[&str])], truncated: bool) {
    let commits: Vec<Value> = commits
        .iter()
        .map(|(commit, run_ids)| json!({"commit": commit, "run_ids": run_ids}))
        .collect();
    let tip = commits.last().expect("a commit")["commit"].clone();
    send(
        address,
        "/v1/pushes",
        json!({
            "repository": REPOSITORY, "sender": SENDER, "truncated": truncated,
            "commits": commits,
            "ref_updates": [{"ref": "refs/heads/main", "old": null, "new": tip}]
        }),
    )
    .await;
}

async fn link(address: SocketAddr, commit: &str, run_ids: &[&str]) {
    send(
        address,
        "/v1/commit-links",
        json!({"repository": REPOSITORY, "sender": SENDER, "commit": commit,
               "run_ids": run_ids}),
    )
    .await;
}

async fn times(pool: &PgPool, commit: &str) -> Option<Times> {
    sqlx::query_as(
        "select first_push_at, first_check_at from commit_summaries
         where repository_id = (select repository_id from repository_names where name = $1) and commit_sha = $2",
    )
    .bind(REPOSITORY)
    .bind(commit)
    .fetch_optional(pool)
    .await
    .expect("read the commit summary")
}

async fn summaries(pool: &PgPool) -> Vec<Summary> {
    sqlx::query_as(
        "select commit_sha, first_push_at, first_check_at from commit_summaries
         where repository_id = (select repository_id from repository_names where name = $1) order by commit_sha",
    )
    .bind(REPOSITORY)
    .fetch_all(pool)
    .await
    .expect("read the commit summaries")
}

async fn runs(pool: &PgPool) -> Vec<Runs> {
    sqlx::query_as(
        "select commit_sha, execution_point, runs, runs_not_passed from commit_summary_runs
         where repository_id = (select repository_id from repository_names where name = $1) order by commit_sha, execution_point",
    )
    .bind(REPOSITORY)
    .fetch_all(pool)
    .await
    .expect("read the commit summary runs")
}

async fn seen(pool: &PgPool) -> Vec<Seen> {
    sqlx::query_as(
        "select rule_set_id, version, first_seen_at, last_seen_at from rule_set_versions_seen
         where repository_id = (select repository_id from repository_names where name = $1) order by rule_set_id, version",
    )
    .bind(REPOSITORY)
    .fetch_all(pool)
    .await
    .expect("read the Rule Set versions seen")
}

async fn received(pool: &PgPool, table: &str, nth: i64) -> DateTime<Utc> {
    let order = if table == "pushes" {
        "id"
    } else {
        "received_at, id"
    };
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "select received_at from {table} order by {order} offset $1 limit 1"
    )))
    .bind(nth)
    .fetch_one(pool)
    .await
    .expect("read the receipt time")
}

/// The runs of each commit as the push records read lists them for the newest record.
async fn read_runs(address: SocketAddr, commit: &str) -> Vec<Runs> {
    let path = format!("/v1/commits/pushes?repository={REPOSITORY}&commit={commit}");
    let (status, body) = tokio::task::spawn_blocking(move || get(address, &path))
        .await
        .expect("the request finishes");
    assert_eq!(status, 200, "{body}");
    let records: Value = serde_json::from_str(&body).expect("a JSON body");
    records[0]["commits"]
        .as_array()
        .expect("the commits")
        .iter()
        .filter(|pushed| pushed["commit"] == commit)
        .flat_map(|pushed| pushed["runs"].as_array().expect("the runs").clone())
        .map(|runs| {
            (
                commit.to_owned(),
                runs["execution_point"]
                    .as_str()
                    .expect("a point")
                    .to_owned(),
                runs["count"].as_i64().expect("a count"),
                runs["not_passed"].as_i64().expect("a count"),
            )
        })
        .collect()
}

fn counted(commit: &str, point: &str, total: i64, not_passed: i64) -> Runs {
    (commit.to_owned(), point.to_owned(), total, not_passed)
}

// @verifies REQ-0128: a push records the first push of its commits and counts the runs it links
// once per distinct, non-empty execution point.
#[tokio::test]
async fn a_push_counts_its_linked_runs() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_open_service(pool.clone()).await;
    run(address, RUN_A, &["pre-commit", "commit-msg"], "PASS").await;
    run(address, RUN_B, &["pre-commit", "pre-commit", ""], "FAIL").await;
    run(address, RUN_C, &["pre-commit"], "PASS").await;

    push(
        address,
        &[(FIRST, &[RUN_A, RUN_B]), (SECOND, &[RUN_C])],
        false,
    )
    .await;

    let pushed_at = received(&pool, "pushes", 0).await;
    assert_eq!(
        summaries(&pool).await,
        vec![
            (FIRST.to_owned(), Some(pushed_at), None),
            (SECOND.to_owned(), Some(pushed_at), None),
        ]
    );
    let expected = vec![
        counted(FIRST, "commit-msg", 1, 0),
        counted(FIRST, "pre-commit", 2, 1),
        counted(SECOND, "pre-commit", 1, 0),
    ];
    assert_eq!(runs(&pool).await, expected);
    assert_eq!(read_runs(address, SECOND).await, expected[2..]);
}

// @verifies REQ-0128: a run relinked by a later push or a newer commit link moves its counts to
// the commit of its newest link.
#[tokio::test]
async fn a_relinked_run_counts_for_its_newest_link() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_open_service(pool.clone()).await;
    run(address, RUN_A, &["pre-commit"], "FAIL").await;
    run(address, RUN_B, &["pre-commit"], "PASS").await;
    push(address, &[(FIRST, &[RUN_A, RUN_B])], false).await;

    push(address, &[(SECOND, &[RUN_A])], false).await;

    assert_eq!(
        runs(&pool).await,
        vec![
            counted(FIRST, "pre-commit", 1, 0),
            counted(SECOND, "pre-commit", 1, 1),
        ]
    );
    assert_eq!(
        (
            read_runs(address, FIRST).await,
            read_runs(address, SECOND).await
        ),
        (
            vec![counted(FIRST, "pre-commit", 1, 0)],
            vec![counted(SECOND, "pre-commit", 1, 1)]
        )
    );

    link(address, THIRD, &[RUN_B]).await;

    assert_eq!(runs(&pool).await, vec![counted(SECOND, "pre-commit", 1, 1)]);
}

// @verifies REQ-0128: a run attestation stored after the push that links it counts for the
// commit of its newest link, and one without a link counts nowhere.
#[tokio::test]
async fn a_run_arriving_after_the_push_is_counted() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_open_service(pool.clone()).await;
    push(address, &[(FIRST, &[RUN_A, RUN_B])], false).await;
    assert_eq!(runs(&pool).await, Vec::<Runs>::new());

    run(address, RUN_A, &["pre-commit", "commit-msg"], "PASS").await;
    run(address, RUN_B, &["pre-commit"], "ERROR").await;
    run(address, RUN_C, &["pre-commit"], "FAIL").await;

    let expected = vec![
        counted(FIRST, "commit-msg", 1, 0),
        counted(FIRST, "pre-commit", 2, 1),
    ];
    assert_eq!(runs(&pool).await, expected);
    assert_eq!(read_runs(address, FIRST).await, expected);
}

// @verifies REQ-0128: the first check of a commit is kept whether it comes before or after the
// first push, and a later push or check never moves a first time.
#[tokio::test]
async fn checks_before_and_after_the_push_record_the_first_check() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_open_service(pool.clone()).await;
    check(address, FIRST, json!([])).await;
    let early_check = received(&pool, "attestations", 0).await;
    assert_eq!(times(&pool, FIRST).await, Some((None, Some(early_check))));

    push(address, &[(FIRST, &[]), (SECOND, &[])], false).await;
    let pushed_at = received(&pool, "pushes", 0).await;
    check(address, SECOND, json!([])).await;
    let late_check = received(&pool, "attestations", 1).await;
    check(address, FIRST, json!([])).await;
    push(address, &[(SECOND, &[])], false).await;

    assert_eq!(
        summaries(&pool).await,
        vec![
            (FIRST.to_owned(), Some(pushed_at), Some(early_check)),
            (SECOND.to_owned(), Some(pushed_at), Some(late_check)),
        ]
    );
}

// @verifies REQ-0128: a truncated push records only the commits it carries.
#[tokio::test]
async fn a_truncated_push_records_the_commits_it_carries() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_open_service(pool.clone()).await;
    run(address, RUN_A, &["pre-push"], "PASS").await;

    push(address, &[(SECOND, &[RUN_A])], true).await;

    let pushed_at = received(&pool, "pushes", 0).await;
    assert_eq!(
        (summaries(&pool).await, runs(&pool).await),
        (
            vec![(SECOND.to_owned(), Some(pushed_at), None)],
            vec![counted(SECOND, "pre-push", 1, 0)]
        )
    );
}

// @verifies REQ-0129: check attestations record the first and last time they bind a Rule Set
// version for `check`; other bindings and other attestations record nothing.
#[tokio::test]
async fn a_rule_set_version_seen_twice_keeps_its_first_and_last_time() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_open_service(pool.clone()).await;
    let binding = |id: &str, version: &str, points: &[&str]| {
        json!({"source": RULES, "path": "sets", "id": id, "version": version,
               "execution_points": points})
    };
    check(address, FIRST, json!([binding("base", "1.0", &["check"])])).await;
    check(
        address,
        SECOND,
        json!([
            binding("base", "1.0", &["pre-commit", "check"]),
            binding("base", "1.0", &["check"]),
            binding("local", "2.0", &["pre-commit"])
        ]),
    )
    .await;
    send(
        address,
        "/v1/attestations",
        json!({
            "sender": SENDER,
            "attestation": {
                "schema_version": 1, "repository": REPOSITORY, "execution_points": ["ci"],
                "overall": "PASS", "results": [],
                "rule_sets": [binding("ci-only", "3.0", &["check"])]
            }
        }),
    )
    .await;

    let first = received(&pool, "attestations", 0).await;
    let last = received(&pool, "attestations", 1).await;
    assert!(first < last);
    assert_eq!(
        seen(&pool).await,
        vec![("base".to_owned(), "1.0".to_owned(), first, last)]
    );
}

// @verifies REQ-0167: the backfill derives the commit summaries and Rule Set versions seen from
// the stored records, keeps what ingest recorded, and a rerun changes nothing.
#[tokio::test]
async fn the_backfill_derives_summaries_and_versions_once() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_open_service(pool.clone()).await;
    let bindings = json!([{"source": RULES, "path": "sets", "id": "base", "version": "1.0",
                           "execution_points": ["check"]}]);
    run(address, RUN_A, &["pre-commit"], "FAIL").await;
    run(address, RUN_B, &["pre-commit"], "PASS").await;
    check(address, FIRST, bindings.clone()).await;
    push(address, &[(FIRST, &[RUN_A, RUN_B])], false).await;
    push(address, &[(SECOND, &[RUN_A])], false).await;
    check(address, SECOND, bindings.clone()).await;
    let ingested = (summaries(&pool).await, runs(&pool).await, seen(&pool).await);
    // The records above stand for those stored before ingest maintained the summaries; the
    // summary of the second commit stays as ingest recorded it.
    sqlx::raw_sql(
        "delete from commit_summaries where commit_sha like '1%';
         delete from commit_summary_runs where commit_sha like '1%';
         update commit_summary_runs set runs = 5;
         truncate rule_set_versions_seen;",
    )
    .execute(&pool)
    .await
    .expect("forget part of the summaries");

    repository_days::close_at(&pool, Utc::now())
        .await
        .expect("close the first day");
    let first = backfill::run_pending(&pool, &OverviewConfig::default())
        .await
        .expect("backfill");
    let after_first = (summaries(&pool).await, runs(&pool).await, seen(&pool).await);
    // A rerun as on a database that `ledger backfill` filled before the ledger recorded backfills.
    forget_backfills(&pool).await;
    let second = backfill::run_pending(&pool, &OverviewConfig::default())
        .await
        .expect("backfill again");

    assert_eq!((first, second), (true, true));
    assert_eq!(after_first, ingested);
    assert_eq!(
        (summaries(&pool).await, runs(&pool).await, seen(&pool).await),
        ingested
    );
}

// @verifies REQ-0125, REQ-0128: a repository identity longer than 256 characters, up to the
// gateway's bound of 2,048, is ingested and kept in the rule result aggregates and commit summaries.
#[tokio::test]
async fn a_long_repository_name_is_kept_in_the_report_tables() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_open_service(pool.clone()).await;
    let repository = format!("github.com/owner/{}", "n".repeat(2048 - 17));
    let result = json!({"id": "format", "kind": "check", "status": "PASS",
                        "rule": {"source": RULES, "path": "checks", "id": "format",
                                 "version": "1.0", "digest": "v1:sha256:example"}});
    send(
        address,
        "/v1/attestations",
        json!({
            "sender": SENDER,
            "attestation": {
                "schema_version": 1, "repository": repository, "run_id": RUN_A,
                "execution_points": ["pre-commit"], "overall": "PASS", "results": [result]
            }
        }),
    )
    .await;
    send(
        address,
        "/v1/pushes",
        json!({
            "repository": repository, "sender": SENDER, "truncated": false,
            "commits": [{"commit": FIRST, "run_ids": [RUN_A]}],
            "ref_updates": [{"ref": "refs/heads/main", "old": null, "new": FIRST}]
        }),
    )
    .await;
    send(
        address,
        "/v1/attestations",
        json!({
            "sender": "ci",
            "attestation": {
                "schema_version": 1, "repository": repository, "commit": FIRST,
                "execution_points": ["check"], "overall": "PASS", "results": [result]
            }
        }),
    )
    .await;

    let counts: (i64, i64, i64, i64) = sqlx::query_as(
        "select (select count(*) from rule_result_days where repository_id = (select repository_id from repository_names where name = $1)),
                (select count(*) from rule_result_totals where repository_id = (select repository_id from repository_names where name = $1)),
                (select count(*) from commit_summaries where repository_id = (select repository_id from repository_names where name = $1)
                   and first_push_at is not null and first_check_at is not null),
                (select count(*) from commit_summary_runs where repository_id = (select repository_id from repository_names where name = $1))",
    )
    .bind(&repository)
    .fetch_one(&pool)
    .await
    .expect("read the report tables");
    assert_eq!(counts, (2, 2, 1, 1));
}

async fn forget_backfills(pool: &PgPool) {
    sqlx::raw_sql("truncate backfills")
        .execute(pool)
        .await
        .expect("forget the completed backfills");
}
