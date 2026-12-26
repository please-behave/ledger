mod support {
    pub mod postgres;
}

use sqlx::migrate::Migrator;
use support::postgres::postgres;

const MIGRATIONS: Migrator = sqlx::migrate!();
/// The last schema that keys state by the name of a repository, which the statements here use.
const KEYED_BY_NAME: i64 = 20_270_102_000_001;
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

    MIGRATIONS
        .run_to(KEYED_BY_NAME, &pool)
        .await
        .expect("expand");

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
    MIGRATIONS
        .run_to(KEYED_BY_NAME, &pool)
        .await
        .expect("migrate");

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
    MIGRATIONS
        .run_to(KEYED_BY_NAME, &pool)
        .await
        .expect("migrate");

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

const BEFORE_SEED: i64 = 20_261_219_000_015;
const SETTING: &str = "
    insert into repository_monitoring (repository, mode, note, set_by, set_by_name, set_at)
    values ($1, 'ignored', 'Profile README only', '123', 'A. Viewer', '2026-12-01T10:00:00Z')";

// @verifies REQ-0120: a setting from before the history gets one set event with its stored time and actor, once.
#[tokio::test]
async fn the_seed_appends_one_event_for_each_setting_without_one() {
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(BEFORE_SEED, &pool)
        .await
        .expect("apply the schema before the seed");
    for repository in ["github.com/owner/seeded", "github.com/owner/recorded"] {
        sqlx::query(SETTING)
            .bind(repository)
            .execute(&pool)
            .await
            .expect("store a current setting");
    }
    sqlx::query(
        "insert into repository_monitoring_events
             (repository, event, mode, note, actor_id, actor_name, occurred_at)
         values ('github.com/owner/recorded', 'set', 'lenient', 'Earlier', '9', 'C. Viewer',
                 '2026-11-01T10:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("store an event");

    MIGRATIONS.run_to(KEYED_BY_NAME, &pool).await.expect("seed");

    let events: Vec<(String, String, Option<String>, String, String, String)> = sqlx::query_as(
        "select repository, event, mode, actor_id, actor_name, occurred_at::text
         from repository_monitoring_events order by repository",
    )
    .fetch_all(&pool)
    .await
    .expect("read the events");
    assert_eq!(
        events,
        vec![
            (
                "github.com/owner/recorded".to_owned(),
                "set".to_owned(),
                Some("lenient".to_owned()),
                "9".to_owned(),
                "C. Viewer".to_owned(),
                "2026-11-01 10:00:00+00".to_owned()
            ),
            (
                "github.com/owner/seeded".to_owned(),
                "set".to_owned(),
                Some("ignored".to_owned()),
                "123".to_owned(),
                "A. Viewer".to_owned(),
                "2026-12-01 10:00:00+00".to_owned()
            ),
        ]
    );
}
