mod support {
    pub mod http_get;
    pub mod http_get_as;
    pub mod http_post;
    pub mod http_response;
    pub mod migrated;
    pub mod open_repositories;
    pub mod postgres;
    pub mod registered_rules;
}

use chrono::Utc;
use ledger::config::OverviewConfig;
use ledger::{backfill, database, http, repository_days};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::net::SocketAddr;
use support::http_get::get;
use support::http_post::post;
use support::migrated::{migrated_pool, migrated_postgres};
use support::open_repositories::open_repositories;
use support::registered_rules::seed_v2_check;
use tokio::net::TcpListener;

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const SOURCE: &str = "github.com/team/rules";
const REPOSITORY: &str = "github.com/owner/name";

#[derive(Debug, PartialEq, sqlx::FromRow)]
struct DailyRow {
    repository: String,
    day: String,
    rule_source: String,
    rule_local_id: String,
    version_and_point: String,
    runs: i64,
    statuses: Vec<i64>,
    durations: Vec<Option<i64>>,
}

type Total = (String, String, String, i64, i64, bool);

async fn start_open_service(pool: PgPool) -> SocketAddr {
    open_repositories(&pool).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(http::run(listener, pool));
    address
}

fn rule(version: &str) -> Value {
    json!({"source": SOURCE, "path": "checks", "id": "format", "version": version,
           "digest": "v1:sha256:example"})
}

fn result(status: &str, version: &str, duration: Option<i64>) -> Value {
    let mut result = json!({"id": "format-result", "kind": "check", "status": status,
                            "rule": rule(version)});
    if let Some(duration) = duration {
        result["duration_ms"] = json!(duration);
    }
    result
}

fn bare_result(status: &str) -> Value {
    json!({"id": "lint", "kind": "check", "status": status})
}

fn envelope(repository: &str, points: &[&str], results: &[Value]) -> Value {
    json!({
        "sender": "ci",
        "attestation": {
            "schema_version": 1,
            "repository": repository,
            "commit": COMMIT,
            "execution_points": points,
            "overall": "PASS",
            "results": results
        }
    })
}

async fn ingest(address: SocketAddr, envelope: Value) -> String {
    let body = envelope.to_string();
    let (status, body) =
        tokio::task::spawn_blocking(move || post(address, "/v1/attestations", &body))
            .await
            .expect("the request finishes");
    assert_eq!(status, 201, "{body}");
    let body: Value = serde_json::from_str(&body).expect("a JSON body");
    body["id"].as_str().expect("the id").to_owned()
}

async fn read_json(address: SocketAddr, path: String) -> (u16, Value) {
    let (status, body) = tokio::task::spawn_blocking(move || get(address, &path))
        .await
        .expect("the request finishes");
    (status, serde_json::from_str(&body).unwrap_or(Value::Null))
}

async fn days(pool: &PgPool) -> Vec<DailyRow> {
    sqlx::query_as(
        "select (select name from repositories where id = repository_id) as repository, day::text as day, rule_source, rule_local_id,
                rule_version || '@' || execution_point as version_and_point, runs,
                array[pass_count, fail_count, error_count, not_run_count, warn_count] as statuses,
                array[duration_sum_ms, duration_count, duration_max_ms] as durations
         from rule_result_days
         order by repository, day, rule_source, rule_path, rule_local_id, rule_version, execution_point",
    )
    .fetch_all(pool)
    .await
    .expect("read the days")
}

async fn totals(pool: &PgPool) -> Vec<Total> {
    sqlx::query_as(
        "select rule_local_id, rule_version, execution_point, runs, failures,
                last_failure_at is not null
         from rule_result_totals
         order by repository_id, rule_source, rule_path, rule_local_id, rule_version, execution_point",
    )
    .fetch_all(pool)
    .await
    .expect("read the totals")
}

fn day(
    repository: &str,
    date: &str,
    rule: (&str, &str, &str),
    point: &str,
    statuses: [i64; 5],
    durations: (i64, i64, Option<i64>),
) -> DailyRow {
    DailyRow {
        repository: repository.to_owned(),
        day: date.to_owned(),
        rule_source: rule.0.to_owned(),
        rule_local_id: rule.1.to_owned(),
        version_and_point: format!("{}@{point}", rule.2),
        runs: statuses.iter().sum(),
        statuses: statuses.to_vec(),
        durations: vec![Some(durations.0), Some(durations.1), durations.2],
    }
}

fn total(id: &str, version: &str, point: &str, runs: i64, failures: i64) -> Total {
    (
        id.to_owned(),
        version.to_owned(),
        point.to_owned(),
        runs,
        failures,
        failures > 0,
    )
}

async fn utc_today(pool: &PgPool) -> String {
    sqlx::query_scalar("select ((now() at time zone 'UTC')::date)::text")
        .fetch_one(pool)
        .await
        .expect("read the date")
}

// @verifies REQ-0125: ingest counts each result per UTC day, repository, rule identity and version
// and distinct execution point, per status, with the durations that are present.
#[tokio::test]
async fn ingest_counts_results_per_status_execution_point_and_duration() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_open_service(pool.clone()).await;

    ingest(
        address,
        envelope(
            REPOSITORY,
            &["pre-commit", "ci", "pre-commit"],
            &[
                result("PASS", "1.0", Some(120)),
                result("FAIL", "1.0", Some(300)),
                result("ERROR", "1.0", None),
                bare_result("NOT_RUN"),
                bare_result("WARN"),
            ],
        ),
    )
    .await;
    ingest(
        address,
        envelope(REPOSITORY, &["ci"], &[result("PASS", "1.0", Some(80))]),
    )
    .await;

    let today = utc_today(&pool).await;
    let format = (SOURCE, "format", "1.0");
    let lint = ("", "lint", "");
    assert_eq!(
        days(&pool).await,
        vec![
            day(
                REPOSITORY,
                &today,
                lint,
                "ci",
                [0, 0, 0, 1, 1],
                (0, 0, None)
            ),
            day(
                REPOSITORY,
                &today,
                lint,
                "pre-commit",
                [0, 0, 0, 1, 1],
                (0, 0, None)
            ),
            day(
                REPOSITORY,
                &today,
                format,
                "ci",
                [2, 1, 1, 0, 0],
                (500, 3, Some(300))
            ),
            day(
                REPOSITORY,
                &today,
                format,
                "pre-commit",
                [1, 1, 1, 0, 0],
                (420, 2, Some(300))
            ),
        ]
    );
    assert_eq!(
        totals(&pool).await,
        vec![
            total("lint", "", "ci", 2, 0),
            total("lint", "", "pre-commit", 2, 0),
            total("format", "1.0", "ci", 4, 2),
            total("format", "1.0", "pre-commit", 3, 2),
        ]
    );
}

// @verifies REQ-0125, REQ-0167: the day is the UTC day of receipt whatever the session's time zone.
#[tokio::test]
async fn the_day_boundary_is_utc() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_open_service(pool.clone()).await;
    let before = ingest(
        address,
        envelope(REPOSITORY, &["ci"], &[result("PASS", "1.0", None)]),
    )
    .await;
    let after = ingest(
        address,
        envelope(REPOSITORY, &["ci"], &[result("FAIL", "1.0", None)]),
    )
    .await;
    sqlx::query(
        "update attestations set received_at = case id::text
             when $1 then '2026-12-18T23:59:59.999999Z'::timestamptz
             else '2026-12-19T00:00:00Z'::timestamptz end
         where id::text in ($1, $2)",
    )
    .bind(&before)
    .bind(&after)
    .execute(&pool)
    .await
    .expect("move the attestations around midnight UTC");
    sqlx::raw_sql("truncate rule_result_days, rule_result_totals")
        .execute(&pool)
        .await
        .expect("forget the aggregates");
    let far_east = database::connect(&format!(
        "{}?options=-c%20timezone%3DPacific%2FKiritimati",
        postgres.url
    ))
    .await
    .expect("connect in UTC+14");

    backfill::run_pending(&far_east, &OverviewConfig::default())
        .await
        .expect("backfill");

    let format = (SOURCE, "format", "1.0");
    assert_eq!(
        days(&pool).await,
        vec![
            day(
                REPOSITORY,
                "2026-12-18",
                format,
                "ci",
                [1, 0, 0, 0, 0],
                (0, 0, None)
            ),
            day(
                REPOSITORY,
                "2026-12-19",
                format,
                "ci",
                [0, 1, 0, 0, 0],
                (0, 0, None)
            ),
        ]
    );
}

// @verifies REQ-0125, REQ-0167: the backfill skips legacy empty IDs, adds only missing results, and a rerun adds nothing.
#[tokio::test]
async fn the_backfill_counts_each_result_once() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_open_service(pool.clone()).await;
    let other = "github.com/owner/other";
    ingest(
        address,
        envelope(REPOSITORY, &["ci"], &[result("FAIL", "1.0", Some(40))]),
    )
    .await;
    let legacy = ingest(
        address,
        envelope(other, &["pre-push"], &[bare_result("PASS")]),
    )
    .await;
    sqlx::query(
        "insert into attestation_results (attestation_id, position, rule_id, kind, status)
         values ($1::text::uuid, 1, '', 'check', 'FAIL')",
    )
    .bind(legacy)
    .execute(&pool)
    .await
    .expect("seed a result stored before ingest required a non-empty ID");
    // The attestations above stand for those stored before ingest maintained the aggregates.
    sqlx::raw_sql("truncate rule_result_days, rule_result_totals")
        .execute(&pool)
        .await
        .expect("forget the aggregates");
    ingest(
        address,
        envelope(REPOSITORY, &["ci"], &[result("PASS", "1.0", Some(60))]),
    )
    .await;
    repository_days::close_at(&pool, Utc::now())
        .await
        .expect("close the days");

    let first = backfill::run_pending(&pool, &OverviewConfig::default())
        .await
        .expect("backfill");
    let after_first = (days(&pool).await, totals(&pool).await);
    // A rerun as on a database that `ledger backfill` filled before the ledger recorded backfills.
    forget_backfills(&pool).await;
    let second = backfill::run_pending(&pool, &OverviewConfig::default())
        .await
        .expect("backfill again");

    let today = utc_today(&pool).await;
    assert_eq!((first, second), (true, true));
    assert_eq!(
        after_first,
        (
            vec![
                day(
                    REPOSITORY,
                    &today,
                    (SOURCE, "format", "1.0"),
                    "ci",
                    [1, 1, 0, 0, 0],
                    (100, 2, Some(60))
                ),
                day(
                    other,
                    &today,
                    ("", "lint", ""),
                    "pre-push",
                    [1, 0, 0, 0, 0],
                    (0, 0, None)
                ),
            ],
            vec![
                total("format", "1.0", "ci", 2, 1),
                total("lint", "", "pre-push", 1, 0),
            ]
        )
    );
    assert_eq!((days(&pool).await, totals(&pool).await), after_first);
}

// @verifies REQ-0127, REQ-0080: the rule read sums the totals of each version and execution
// point over the visible repositories only, matching either spelling of the version.
#[tokio::test]
async fn the_rule_read_counts_runs_in_visible_repositories() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_open_service(pool.clone()).await;
    seed_v2_check(&pool, &rule("1.0"), COMMIT).await;
    seed_v2_check(&pool, &rule("2.0"), COMMIT).await;
    let hidden = "github.com/owner/hidden";
    let other = "github.com/owner/other";
    ingest(
        address,
        envelope(
            REPOSITORY,
            &["ci", "pre-commit"],
            &[result("PASS", "1.0.0", None)],
        ),
    )
    .await;
    ingest(
        address,
        envelope(other, &["ci"], &[result("ERROR", "1.0", None)]),
    )
    .await;
    ingest(
        address,
        envelope(other, &["ci"], &[result("PASS", "1.0", None)]),
    )
    .await;
    ingest(
        address,
        envelope(hidden, &["pre-commit"], &[result("FAIL", "1.0", None)]),
    )
    .await;
    sqlx::query(
        "delete from repository_access_users where repository_id = (
             select repository_id from repository_inventory where name = 'hidden')",
    )
    .execute(&pool)
    .await
    .expect("hide a repository");
    let last_failure: String = sqlx::query_scalar(
        r#"select to_char(last_failure_at at time zone 'utc', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')
           from rule_result_totals join repositories on id = repository_id
           where name = $1"#,
    )
    .bind(other)
    .fetch_one(&pool)
    .await
    .expect("read the last failure");

    let (status, versions) = read_json(
        address,
        format!("/v1/rules/detail?source={SOURCE}&path=checks&id=format"),
    )
    .await;

    assert_eq!(status, 200);
    let schema: Value =
        serde_json::from_str(include_str!("../why/contracts/read/rule.schema.json")).unwrap();
    let list_schema: Value =
        serde_json::from_str(include_str!("../why/contracts/read/rules.schema.json")).unwrap();
    let registry = jsonschema::Registry::new()
        .add("https://ledger.example/rules.schema.json", list_schema)
        .unwrap()
        .prepare()
        .unwrap();
    jsonschema::draft202012::options()
        .with_base_uri("https://ledger.example/rule.schema.json")
        .with_registry(&registry)
        .build(&schema)
        .unwrap()
        .validate(&versions)
        .expect("the response follows the contract");
    let results: Vec<&Value> = versions
        .as_array()
        .expect("an array")
        .iter()
        .map(|version| &version["results"])
        .collect();
    assert_eq!(
        results,
        [
            &json!([
                {"execution_point": "ci", "runs": 3, "failures": 1,
                 "last_failure_at": last_failure, "never_failed": false},
                {"execution_point": "pre-commit", "runs": 1, "failures": 0, "never_failed": true}
            ]),
            &json!([])
        ]
    );
}

async fn forget_backfills(pool: &PgPool) {
    sqlx::raw_sql("truncate backfills")
        .execute(pool)
        .await
        .expect("forget the completed backfills");
}
