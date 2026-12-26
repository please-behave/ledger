mod support {
    pub mod postgres;
}

use sqlx::migrate::Migrator;
use sqlx::types::chrono::NaiveDate;
use support::postgres::postgres;

const MIGRATIONS: Migrator = sqlx::migrate!();
/// The last schema that keys state by the name of a repository, which the statements here use.
const KEYED_BY_NAME: i64 = 20_270_102_000_001;
const PREVIOUS_RELEASE: i64 = 20_261_214_000_007;
const REQUIREMENTS_EXPANSION: i64 = 20_261_214_000_009;
const REQUIREMENT: &str = "
    insert into repository_policy_requirements
        (repository, rule_set_source, rule_set_path, rule_set_id, evidenced)
    values ('github.com/owner/name', 'github.com/sets', 'sets', 'base', true)";
const STAGE: &str = "
    insert into repository_policy_requirement_stages
        (repository, rule_set_source, rule_set_path, rule_set_id, policy_source, policy_path,
         policy_ref, policy_version, assignment, stage_date, minimum_version)
    values ('github.com/owner/name', 'github.com/sets', 'sets', 'base', 'github.com/policies', '.',
            'refs/heads/main', '1.0', 0, '2026-12-14', '2.1')";

const CURRENT_STAGE: &str = "
    insert into repository_policy_requirement_stages
        (repository, rule_set_source, rule_set_path, rule_set_id, policy_source, policy_path,
         policy_ref, assignment, stage_date, minimum_version)
    values ('github.com/owner/name', 'github.com/sets', 'sets', 'base', 'github.com/policies', '.',
            'refs/heads/main', 0, '2026-12-14', '2.1')";

// @verifies REQ-0002: migrate applies the policy requirements expansion on the schema of the previous release.
#[tokio::test]
async fn the_policy_requirements_expansion_applies_to_the_previous_release_and_accepts_plain_sql() {
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(PREVIOUS_RELEASE, &pool)
        .await
        .expect("apply the previous release");

    MIGRATIONS
        .run_to(REQUIREMENTS_EXPANSION, &pool)
        .await
        .expect("expand");
    sqlx::raw_sql(REQUIREMENT)
        .execute(&pool)
        .await
        .expect("write the requirement");
    sqlx::raw_sql(STAGE)
        .execute(&pool)
        .await
        .expect("write the stage");

    let stages: Vec<(String, bool, NaiveDate, String, String)> =
        sqlx::query_as(
            "select r.rule_set_id, r.evidenced, s.stage_date, s.minimum_version, s.minimum_version_key::text
             from repository_policy_requirements r
             join repository_policy_requirement_stages s using (repository, rule_set_source, rule_set_path, rule_set_id)",
        )
        .fetch_all(&pool)
        .await
        .expect("read the requirement with its stage");
    assert_eq!(stages.len(), 1);
    assert_eq!(stages[0].0, "base");
    assert!(stages[0].1);
    assert_eq!(stages[0].3, "2.1");
    assert_eq!(stages[0].4, "{2,1,0}");
}

#[tokio::test]
async fn a_stage_needs_its_requirement_and_leaves_with_it() {
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(KEYED_BY_NAME, &pool)
        .await
        .expect("migrate");

    let orphan = sqlx::raw_sql(CURRENT_STAGE).execute(&pool).await;
    sqlx::raw_sql(REQUIREMENT)
        .execute(&pool)
        .await
        .expect("requirement");
    sqlx::raw_sql(CURRENT_STAGE)
        .execute(&pool)
        .await
        .expect("stage");
    sqlx::raw_sql("delete from repository_policy_requirements")
        .execute(&pool)
        .await
        .expect("delete");
    let remaining: i64 =
        sqlx::query_scalar("select count(*) from repository_policy_requirement_stages")
            .fetch_one(&pool)
            .await
            .expect("count");

    assert!(
        orphan.is_err(),
        "a stage without its requirement is rejected"
    );
    assert_eq!(remaining, 0);
}
