mod support {
    pub mod postgres;
}

use sqlx::migrate::Migrator;
use support::postgres::postgres;

const MIGRATIONS: Migrator = sqlx::migrate!();
const PREVIOUS_RELEASE: i64 = 20_261_214_000_009;
const WAIVER_EXPANSION: i64 = 20_261_215_000_001;
const OLD_SUMMARY: &str = "
    insert into repository_policy_summaries (repository, applies_from, outcome, reasons)
    values ('github.com/owner/name', '2026-12-14', 'missing', '[]')";
const WAIVED_SUMMARY: &str = "
    insert into repository_policy_summaries (repository, applies_from, outcome, reasons)
    values ('github.com/owner/name', '2026-12-15', 'waived',
            '[{\"set\": {\"source\": \"github.com/sets\", \"path\": \"sets\", \"id\": \"base\"},
               \"outcome\": \"waived\", \"reason\": \"Fork.\", \"expires\": \"2027-01-01\"}]')";
const REGISTRATION: &str = "
    insert into policy_registrations (source, path, ref, version, commit_sha, document, digest, sender)
    values ('github.com/policies', '.', 'refs/heads/main', '1.0', repeat('a', 40), '{}', 'digest',
            'github.com/policies')";
const WAIVER: &str = "
    insert into policy_waivers
        (source, path, ref, version_key, repository, rule_set_source, rule_set_path, rule_set_id,
         reason, expires)
    values ('github.com/policies', '.', 'refs/heads/main', array[1, 0, 0], 'github.com/owner/name',
            'github.com/sets', 'sets', 'base', 'Fork.', '2027-01-01')";
const REQUIREMENT: &str = "
    insert into repository_policy_requirements
        (repository, rule_set_source, rule_set_path, rule_set_id, evidenced)
    values ('github.com/owner/name', 'github.com/sets', 'sets', 'base', true)";
const KEPT_WAIVER: &str = "
    insert into repository_policy_waivers
        (repository, rule_set_source, rule_set_path, rule_set_id, policy_source, policy_path,
         policy_ref, policy_version, reason, expires)
    values ('github.com/owner/name', 'github.com/sets', 'sets', 'base', 'github.com/policies', '.',
            'refs/heads/main', '1.0', 'Fork.', '2027-01-01')";
const UNKNOWN_OUTCOME: &str = "
    insert into repository_policy_summaries (repository, applies_from, outcome, reasons)
    values ('github.com/owner/name', '2026-12-16', 'unknown', '[]')";

// @verifies REQ-0002: migrate applies the waiver expansion on the schema of the previous release and keeps its summaries.
#[tokio::test]
async fn the_waiver_expansion_applies_to_the_previous_release_and_accepts_plain_sql() {
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(PREVIOUS_RELEASE, &pool)
        .await
        .expect("apply the previous release");
    sqlx::raw_sql(OLD_SUMMARY)
        .execute(&pool)
        .await
        .expect("a summary of the previous release");

    MIGRATIONS
        .run_to(WAIVER_EXPANSION, &pool)
        .await
        .expect("expand");
    for statement in [
        WAIVED_SUMMARY,
        REGISTRATION,
        WAIVER,
        REQUIREMENT,
        KEPT_WAIVER,
    ] {
        sqlx::raw_sql(statement)
            .execute(&pool)
            .await
            .unwrap_or_else(|error| panic!("{statement}: {error}"));
    }
    assert!(sqlx::raw_sql(UNKNOWN_OUTCOME).execute(&pool).await.is_err());

    let outcomes: Vec<String> =
        sqlx::query_scalar("select outcome from repository_policy_summaries order by applies_from")
            .fetch_all(&pool)
            .await
            .expect("read the summaries");
    assert_eq!(outcomes, ["missing", "waived"]);

    sqlx::raw_sql("delete from repository_policy_requirements")
        .execute(&pool)
        .await
        .expect("drop the requirement");
    let kept: i64 = sqlx::query_scalar("select count(*) from repository_policy_waivers")
        .fetch_one(&pool)
        .await
        .expect("count");
    assert_eq!(kept, 0, "a kept waiver goes with its requirement");
}
