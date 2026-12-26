mod support {
    pub mod postgres;
}

use sqlx::migrate::Migrator;
use support::postgres::postgres;

const MIGRATIONS: Migrator = sqlx::migrate!();
/// The last schema that keys state by the name of a repository, which the statements here use.
const KEYED_BY_NAME: i64 = 20_270_102_000_001;
const PREVIOUS_RELEASE: i64 = 20_261_214_000_003;
const ATTESTATION: &str = "
    insert into attestations
        (id, sender, repository, commit_sha, execution_points, overall, schema_version, document)
    values ('0192f0a0-0000-7000-8000-000000000001', 'ci', 'github.com/owner/name',
            '0123456789abcdef0123456789abcdef01234567', array['check'], 'FAIL', 1, '{}')";
const INCOMPLETE_SET: &str = "
    insert into repository_current_rule_set_completeness
        (repository, rule_set_source, rule_set_path, rule_set_id, version, attestation_id,
         registered, complete, non_passing_members)
    values ('github.com/owner/name', 'github.com/org/rules', 'sets/base.yaml', 'base', '1.2',
            '0192f0a0-0000-7000-8000-000000000001', true, false,
            '[{\"source\":\"github.com/org/rules\",\"path\":\"rules/a.yaml\",\"id\":\"a\",\"version\":\"1.0\",\"status\":\"FAIL\"}]')";
const UNREGISTERED_SET: &str = "
    insert into repository_current_rule_set_completeness
        (repository, rule_set_source, rule_set_path, rule_set_id, version, attestation_id,
         registered, complete)
    values ('github.com/owner/name', 'github.com/org/rules', 'sets/base.yaml', 'base', '2.0',
            '0192f0a0-0000-7000-8000-000000000001', false, false)";
const COMPLETE_BUT_UNREGISTERED_SET: &str = "
    insert into repository_current_rule_set_completeness
        (repository, rule_set_source, rule_set_path, rule_set_id, version, attestation_id,
         registered, complete)
    values ('github.com/owner/name', 'github.com/org/rules', 'sets/base.yaml', 'base', '3.0',
            '0192f0a0-0000-7000-8000-000000000001', false, true)";

// @verifies REQ-0002: migrate applies the rule set completeness expansion on the schema of the previous release.
#[tokio::test]
async fn the_rule_set_completeness_expansion_applies_to_the_previous_release_and_accepts_plain_sql()
{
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
        .expect("store an attestation of the previous release");

    MIGRATIONS
        .run_to(KEYED_BY_NAME, &pool)
        .await
        .expect("expand");
    sqlx::raw_sql(INCOMPLETE_SET)
        .execute(&pool)
        .await
        .expect("write the incomplete set");
    sqlx::raw_sql(UNREGISTERED_SET)
        .execute(&pool)
        .await
        .expect("write the unregistered set");

    let by_set: Vec<(String, String, bool, bool, Option<String>)> = sqlx::query_as(
        "select repository, version, registered, complete, non_passing_members->0->>'status'
         from repository_current_rule_set_completeness
         where rule_set_source = 'github.com/org/rules' and rule_set_path = 'sets/base.yaml'
           and rule_set_id = 'base'
         order by version",
    )
    .fetch_all(&pool)
    .await
    .expect("read by set identity");
    assert_eq!(by_set.len(), 2);
    assert_eq!(
        by_set[0],
        (
            "github.com/owner/name".into(),
            "1.2".into(),
            true,
            false,
            Some("FAIL".into())
        )
    );
    let by_repository: i64 = sqlx::query_scalar(
        "select count(*) from repository_current_rule_set_completeness
         where repository = 'github.com/owner/name'",
    )
    .fetch_one(&pool)
    .await
    .expect("read by repository");
    assert_eq!(by_repository, 2);
}

#[tokio::test]
async fn a_set_version_has_one_row_per_repository_and_an_unregistered_one_is_never_complete() {
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(KEYED_BY_NAME, &pool)
        .await
        .expect("migrate");
    sqlx::raw_sql(ATTESTATION)
        .execute(&pool)
        .await
        .expect("attestation");
    sqlx::raw_sql(INCOMPLETE_SET)
        .execute(&pool)
        .await
        .expect("first");

    let duplicate = sqlx::raw_sql(INCOMPLETE_SET).execute(&pool).await;
    let complete_but_unregistered = sqlx::raw_sql(COMPLETE_BUT_UNREGISTERED_SET)
        .execute(&pool)
        .await;

    assert!(
        duplicate.is_err(),
        "a second row for the version is rejected"
    );
    assert!(
        complete_but_unregistered.is_err(),
        "an unregistered version is not complete"
    );
}
