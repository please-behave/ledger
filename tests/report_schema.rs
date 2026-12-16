mod support {
    pub mod postgres;
}

use sqlx::migrate::Migrator;
use support::postgres::postgres;

const MIGRATIONS: Migrator = sqlx::migrate!();
const PREVIOUS_RELEASE: i64 = 20_261_218_000_000;
const ATTESTATION: &str = "
    insert into attestations
        (id, sender, repository, commit_sha, execution_points, overall, schema_version, document)
    values ('0192f0a0-0000-7000-8000-000000000001', 'ci', 'github.com/owner/name',
            '0123456789abcdef0123456789abcdef01234567', array['check'], 'PASS', 1, '{}')";
const RESULT: &str = "
    insert into attestation_results (attestation_id, position, rule_id, kind, status, duration_ms)
    values ('0192f0a0-0000-7000-8000-000000000001', $1, 'rule', 'check', 'PASS', $2)";

// @verifies REQ-0002: migrate applies the report schema expansion on the schema of the previous release.
#[tokio::test]
async fn the_report_expansion_applies_to_the_previous_release_and_accepts_plain_sql() {
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(PREVIOUS_RELEASE, &pool)
        .await
        .expect("apply the previous release");
    sqlx::raw_sql(ATTESTATION)
        .execute(&pool)
        .await
        .expect("write an attestation of the old shape");

    ledger::database::migrate(&pool).await.expect("expand");

    sqlx::query(RESULT)
        .bind(0)
        .bind(1500)
        .execute(&pool)
        .await
        .expect("write a result with a duration");
    sqlx::query(RESULT)
        .bind(1)
        .bind(None::<i32>)
        .execute(&pool)
        .await
        .expect("write a result without one");
    let durations: Vec<(Option<i32>,)> =
        sqlx::query_as("select duration_ms from attestation_results order by position")
            .fetch_all(&pool)
            .await
            .expect("read the durations");
    assert_eq!(durations, vec![(Some(1500),), (None,)]);

    for bound in [-1, 86_400_001] {
        let rejected = sqlx::query(RESULT).bind(2).bind(bound).execute(&pool).await;
        assert!(rejected.is_err(), "{bound} is out of bounds");
    }
}

#[tokio::test]
async fn the_report_tables_accept_and_return_plain_sql() {
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    ledger::database::migrate(&pool).await.expect("migrate");

    let statements = [
        (
            "insert into repository_state_intervals (repository, dimension, outcome, valid_from, forecast)
             values ('github.com/owner/name', 'status', 'current', '2026-12-19T10:00:00Z', false)"
        ),
        (
            "insert into repository_state_intervals
                 (repository, dimension, rule_set_source, rule_set_path, rule_set_id, outcome, valid_from, forecast)
             values ('github.com/owner/name', 'rule_set', 'github.com/org/rules', 'sets/base.yaml', 'base',
                     'waived', '2027-01-01T00:00:00Z', true)"
        ),
        (
            "insert into repository_monitoring_events
                 (repository, event, mode, note, actor_id, actor_name, occurred_at)
             values ('github.com/owner/name', 'set', 'lenient', 'migration', '42', 'Ada', now())"
        ),
        (
            "insert into repository_monitoring_events (repository, event, actor_id, actor_name, occurred_at)
             values ('github.com/owner/name', 'clear', '42', 'Ada', now())"
        ),
        (
            "insert into rule_result_days
                 (repository, day, rule_source, rule_path, rule_local_id, rule_version, execution_point,
                  runs, pass_count, fail_count, duration_sum_ms, duration_count, duration_max_ms)
             values ('github.com/owner/name', '2026-12-19', 'github.com/org/rules', 'rules/a.yaml', 'a', '1.0',
                     'pre-commit', 2, 1, 1, 300, 2, 200)"
        ),
        (
            "insert into rule_result_totals
                 (repository, rule_source, rule_path, rule_local_id, rule_version, execution_point,
                  first_run_at, last_run_at, last_failure_at, runs, failures)
             values ('github.com/owner/name', 'github.com/org/rules', 'rules/a.yaml', 'a', '1.0', 'pre-commit',
                     now(), now(), now(), 2, 1)"
        ),
        (
            "insert into commit_summaries (repository, commit_sha, first_push_at)
             values ('github.com/owner/name', '0123456789abcdef0123456789abcdef01234567', now())"
        ),
        (
            "insert into commit_summary_runs (repository, commit_sha, execution_point, runs, runs_not_passed)
             values ('github.com/owner/name', '0123456789abcdef0123456789abcdef01234567', 'pre-commit', 3, 1)"
        ),
        (
            "insert into rule_set_versions_seen
                 (repository, rule_set_source, rule_set_path, rule_set_id, version, first_seen_at, last_seen_at)
             values ('github.com/owner/name', 'github.com/org/rules', 'sets/base.yaml', 'base', '1.0', now(), now())"
        ),
    ];
    for statement in statements {
        sqlx::raw_sql(statement)
            .execute(&pool)
            .await
            .unwrap_or_else(|error| panic!("{statement}: {error}"));
    }

    let forecasts: (i64,) = sqlx::query_as(
        "select count(*) from repository_state_intervals where forecast and dimension = 'rule_set'",
    )
    .fetch_one(&pool)
    .await
    .expect("read the intervals");
    let events: (i64,) = sqlx::query_as("select count(*) from repository_monitoring_events")
        .fetch_one(&pool)
        .await
        .expect("read the events");
    let rule_day: (i64, Option<i32>) =
        sqlx::query_as("select runs, duration_max_ms from rule_result_days")
            .fetch_one(&pool)
            .await
            .expect("read the rule day");
    let not_passed: (i64,) = sqlx::query_as("select runs_not_passed from commit_summary_runs")
        .fetch_one(&pool)
        .await
        .expect("read the commit runs");
    assert_eq!(
        (forecasts.0, events.0, rule_day, not_passed.0),
        (1, 2, (2, Some(200)), 1)
    );
}

#[tokio::test]
async fn a_state_interval_has_the_rule_set_identity_exactly_when_its_dimension_is_a_rule_set() {
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    ledger::database::migrate(&pool).await.expect("migrate");

    let status_with_set = sqlx::raw_sql(
        "insert into repository_state_intervals
             (repository, dimension, rule_set_source, rule_set_path, rule_set_id, outcome, valid_from)
         values ('github.com/owner/name', 'status', 's', 'p', 'i', 'current', now())",
    )
    .execute(&pool)
    .await;
    let set_without_identity = sqlx::raw_sql(
        "insert into repository_state_intervals (repository, dimension, outcome, valid_from)
         values ('github.com/owner/name', 'rule_set', 'met', now())",
    )
    .execute(&pool)
    .await;

    assert!(status_with_set.is_err());
    assert!(set_without_identity.is_err());
}
