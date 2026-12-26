mod support {
    pub mod postgres;
}

use sqlx::migrate::Migrator;
use support::postgres::postgres;

const MIGRATIONS: Migrator = sqlx::migrate!();
/// The last schema that keys state by the name of a repository, which the statements here use.
const KEYED_BY_NAME: i64 = 20_270_102_000_001;
const PREVIOUS_RELEASE: i64 = 20_261_213_000_009;
const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
const REPOSITORY: &str = "github.com/owner/name";

const PREVIOUS_FACTS: &str = "
    insert into attestations
        (id, sender, repository, commit_sha, execution_points, overall, schema_version, document)
    values ('0192f0a0-0000-7000-8000-000000000001', 'ci', 'github.com/owner/name',
            '0123456789abcdef0123456789abcdef01234567', array['check'], 'PASS', 1, '{}');
    insert into release_facts (repository, version, commit_sha, sender, auth_method)
    values ('github.com/owner/name', '1.0.0', '0123456789abcdef0123456789abcdef01234567',
            'ci', 'api_key');
    insert into deployment_targets (owner, name) values ('ci', 'production');
    insert into deployment_events (sender, target_name, repository, version, auth_method)
    values ('ci', 'production', 'github.com/owner/name', '1.0.0', 'api_key');
";

const CURRENT_STATE: &str = "
    insert into repository_current_attestations
        (repository, execution_points, context, attestation_id, sender, commit_sha, overall,
         received_at)
    select repository, execution_points, null, id, sender, commit_sha, overall, received_at
    from attestations;
    insert into repository_current_deployments
        (repository, sender, target_name, deployment_event_id, version, received_at)
    select repository, sender, target_name, id, version, received_at from deployment_events;
    insert into repository_current_releases (repository, version, commit_sha, received_at)
    select repository, version, commit_sha, received_at from release_facts;
    insert into repository_current_heads
        (platform, host, owner, name, branch, commit_sha, committed_at, observed_at)
    values ('github', 'github.com', 'owner', 'name', 'main',
            '0123456789abcdef0123456789abcdef01234567', now(), now());
";

// @verifies REQ-0002: migrate applies the current state expansion on the schema of the previous release.
#[tokio::test]
async fn the_current_state_expansion_applies_to_the_previous_release_and_accepts_plain_sql() {
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(PREVIOUS_RELEASE, &pool)
        .await
        .expect("apply the previous release");
    sqlx::raw_sql(PREVIOUS_FACTS)
        .execute(&pool)
        .await
        .expect("store facts of the previous release");

    MIGRATIONS
        .run_to(KEYED_BY_NAME, &pool)
        .await
        .expect("expand");
    sqlx::raw_sql(CURRENT_STATE)
        .execute(&pool)
        .await
        .expect("write the current state");

    let attestation: (String, String, Option<String>, String) = sqlx::query_as(
        "select repository, execution_points::text, context, overall
         from repository_current_attestations",
    )
    .fetch_one(&pool)
    .await
    .expect("read the current attestation");
    assert_eq!(
        attestation,
        (REPOSITORY.into(), "{check}".into(), None, "PASS".into())
    );
    let deployment: (String, String, String, String) = sqlx::query_as(
        "select repository, sender, target_name, version from repository_current_deployments",
    )
    .fetch_one(&pool)
    .await
    .expect("read the current deployment");
    assert_eq!(
        deployment,
        (
            REPOSITORY.into(),
            "ci".into(),
            "production".into(),
            "1.0.0".into()
        )
    );
    let release: (String, String, String) =
        sqlx::query_as("select repository, version, commit_sha from repository_current_releases")
            .fetch_one(&pool)
            .await
            .expect("read the current release");
    assert_eq!(release, (REPOSITORY.into(), "1.0.0".into(), SHA.into()));
    let head: (String, String, String) =
        sqlx::query_as("select repository, branch, commit_sha from repository_current_heads")
            .fetch_one(&pool)
            .await
            .expect("read the current head");
    assert_eq!(head, (REPOSITORY.into(), "main".into(), SHA.into()));
}

#[tokio::test]
async fn the_current_attestation_is_unique_per_execution_points_and_context_even_without_one() {
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(KEYED_BY_NAME, &pool)
        .await
        .expect("migrate");
    sqlx::raw_sql(PREVIOUS_FACTS)
        .execute(&pool)
        .await
        .expect("store facts");
    sqlx::raw_sql(CURRENT_STATE)
        .execute(&pool)
        .await
        .expect("write the current state");

    let duplicate = sqlx::raw_sql(
        "insert into repository_current_attestations
             (repository, execution_points, context, attestation_id, sender, overall, received_at)
         select repository, execution_points, null, id, sender, overall, received_at
         from attestations",
    )
    .execute(&pool)
    .await;
    let other_context = sqlx::raw_sql(
        "insert into repository_current_attestations
             (repository, execution_points, context, attestation_id, sender, overall, received_at)
         select repository, execution_points, 'nightly', id, sender, overall, received_at
         from attestations",
    )
    .execute(&pool)
    .await;

    assert!(
        duplicate.is_err(),
        "a second row without context is rejected"
    );
    assert!(other_context.is_ok(), "another context is a separate row");
}

#[tokio::test]
async fn the_new_indexes_are_valid_after_migrating() {
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(PREVIOUS_RELEASE, &pool)
        .await
        .expect("apply the previous release");
    MIGRATIONS
        .run_to(KEYED_BY_NAME, &pool)
        .await
        .expect("expand");

    for (index, columns) in [
        (
            "deployment_events_repository_recent_idx",
            "(repository, received_at DESC, id DESC)",
        ),
        (
            "attestation_results_attestation_rule_identity_idx",
            "(attestation_id, rule_source, rule_path, rule_local_id)",
        ),
        (
            "repository_state_intervals_rule_set_idx",
            "valid_from DESC, id DESC) INCLUDE (rule_set_source, rule_set_path, rule_set_id, outcome) \
             WHERE (dimension = 'rule_set'::text)",
        ),
    ] {
        let (valid, definition): (bool, String) = sqlx::query_as(
            "select indisvalid, pg_get_indexdef(indexrelid) from pg_index \
             where indexrelid = $1::regclass",
        )
        .bind(index)
        .fetch_one(&pool)
        .await
        .expect("read the index");
        assert!(valid, "{index} is valid");
        assert!(definition.contains(columns), "{index}: {definition}");
    }
}

#[tokio::test]
async fn the_day_tables_accept_bounded_codes_after_migrating() {
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(KEYED_BY_NAME, &pool)
        .await
        .expect("migrate");

    sqlx::query(
        "insert into repository_days
             (repository, day, state, verdict, monitoring, met, failing, outdated, missing,
              no_evidence, waived, seen)
         values ($1, date '2026-12-01', 4, 2, 1, 3, 1, 0, 0, 0, 1, 15),
                ($1, date '2026-12-02', null, null, null, 0, 0, 0, 0, 0, 0, 0)",
    )
    .bind(REPOSITORY)
    .execute(&pool)
    .await
    .expect("store two days");
    for (column, value) in [
        ("state", 5),
        ("verdict", 3),
        ("monitoring", 2),
        ("failing", -1),
        ("seen", 16),
    ] {
        let stored = sqlx::query(sqlx::AssertSqlSafe(format!(
            "update repository_days set {column} = {value}
             where repository = $1 and day = date '2026-12-02'"
        )))
        .bind(REPOSITORY)
        .execute(&pool)
        .await;
        assert!(stored.is_err(), "{column} = {value} is out of range");
    }

    sqlx::query("insert into repository_days_closed (last_day) values (date '2026-12-02')")
        .execute(&pool)
        .await
        .expect("record the last closed day");
    assert!(
        sqlx::query("insert into repository_days_closed (only_row, last_day) values (false, date '2026-12-03')")
            .execute(&pool)
            .await
            .is_err(),
        "the table holds one row"
    );
}
