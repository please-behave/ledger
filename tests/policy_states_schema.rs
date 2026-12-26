mod support {
    pub mod postgres;
}

use sqlx::AssertSqlSafe;
use sqlx::migrate::Migrator;
use support::postgres::postgres;

const MIGRATIONS: Migrator = sqlx::migrate!();
/// The last schema that keys state by the name of a repository, which the statements here use.
const KEYED_BY_NAME: i64 = 20_270_102_000_001;
const PREVIOUS_RELEASE: i64 = 20_261_227_000_001;
const STATE_EXPANSION: i64 = 20_261_228_000_005;
const VERSION_KEYED_REMOVAL: i64 = 20_261_229_000_000;
const COPIED_STATES: &str = "
    insert into policy_states
        (source, path, ref, version, commit_sha, document, digest, sender, registered_at,
         became_current)
    select source, path, ref, version, commit_sha, document, digest, sender, registered_at, true
    from policy_registrations";
const KEPT_ROWS_WITHOUT_VERSION: &str = "
    delete from repository_policy_requirements;
    insert into repository_policy_requirements
        (repository, rule_set_source, rule_set_path, rule_set_id, evidenced)
    values ('github.com/owner/name', 'github.com/sets', 'sets', 'base', true);
    insert into repository_policy_requirement_stages
        (repository, rule_set_source, rule_set_path, rule_set_id, policy_source, policy_path,
         policy_ref, policy_state, assignment, stage_date, minimum_version)
    select 'github.com/owner/name', 'github.com/sets', 'sets', 'base', source, path, ref, id, 0,
           '2026-12-14', '2.1'
    from policy_states;
    insert into repository_policy_waivers
        (repository, rule_set_source, rule_set_path, rule_set_id, policy_source, policy_path,
         policy_ref, policy_state, reason, expires)
    select 'github.com/owner/name', 'github.com/sets', 'sets', 'base', source, path, ref, id,
           'Fork.', '2027-01-01'
    from policy_states";
const OLD_POLICY: &str = "
    insert into policy_registrations (source, path, ref, version, commit_sha, document, digest, sender)
    values ('github.com/policies', '.', 'refs/heads/main', '{version}.0', repeat('a', 40), '{}',
            'digest', 'github.com/policies');
    insert into policy_classes (source, path, ref, version_key, class_id, type)
    values ('github.com/policies', '.', 'refs/heads/main', '{{version},0,0}', 'every', 'all');
    insert into policy_assignments
        (source, path, ref, version_key, position, rule_set_source, rule_set_path, rule_set_id)
    values ('github.com/policies', '.', 'refs/heads/main', '{{version},0,0}', 0,
            'github.com/sets', 'sets', 'base');
    insert into policy_assignment_classes (source, path, ref, version_key, position, class_id)
    values ('github.com/policies', '.', 'refs/heads/main', '{{version},0,0}', 0, 'every');
    insert into policy_assignment_stages
        (source, path, ref, version_key, position, stage_date, minimum_version)
    values ('github.com/policies', '.', 'refs/heads/main', '{{version},0,0}', 0, '2026-12-14', '2.1');
    insert into policy_waivers
        (source, path, ref, version_key, repository, rule_set_source, rule_set_path, rule_set_id,
         reason, expires)
    values ('github.com/policies', '.', 'refs/heads/main', '{{version},0,0}',
            'github.com/owner/name', 'github.com/sets', 'sets', 'base', 'Fork.', '2027-01-01')";
const OLD_KEPT_ROWS: &str = "
    delete from repository_policy_requirements;
    insert into repository_policy_requirements
        (repository, rule_set_source, rule_set_path, rule_set_id, evidenced)
    values ('github.com/owner/name', 'github.com/sets', 'sets', 'base', true);
    insert into repository_policy_requirement_stages
        (repository, rule_set_source, rule_set_path, rule_set_id, policy_source, policy_path,
         policy_ref, policy_version, assignment, stage_date, minimum_version)
    values ('github.com/owner/name', 'github.com/sets', 'sets', 'base', 'github.com/policies', '.',
            'refs/heads/main', '1.0', 0, '2026-12-14', '2.1');
    insert into repository_policy_waivers
        (repository, rule_set_source, rule_set_path, rule_set_id, policy_source, policy_path,
         policy_ref, policy_version, reason, expires)
    values ('github.com/owner/name', 'github.com/sets', 'sets', 'base', 'github.com/policies', '.',
            'refs/heads/main', '1.0', 'Fork.', '2027-01-01')";
const STATE_WITHOUT_VERSION: &str = "
    insert into policy_states
        (source, path, ref, commit_sha, document, digest, sender, became_current)
    values ('github.com/policies', '.', 'refs/heads/main', repeat('b', 40), '{}', 'digest',
            'github.com/policies', true);
    insert into policy_state_classes (state_id, class_id, type, attribute_name)
    select id, 'tier', 'attribute', 'tier' from policy_states;
    insert into policy_state_class_values (state_id, class_id, value)
    select id, 'tier', 'one' from policy_states;
    insert into policy_state_assignments
        (state_id, position, rule_set_source, rule_set_path, rule_set_id)
    select id, 0, 'github.com/sets', 'sets', 'base' from policy_states;
    insert into policy_state_assignment_classes (state_id, position, class_id)
    select id, 0, 'tier' from policy_states;
    insert into policy_state_assignment_stages (state_id, position, stage_date, minimum_version)
    select id, 0, '2026-12-14', '2.1' from policy_states;
    insert into policy_state_waivers
        (state_id, repository, rule_set_source, rule_set_path, rule_set_id, reason, expires)
    select id, 'github.com/owner/name', 'github.com/sets', 'sets', 'base', 'Fork.', '2027-01-01'
    from policy_states";
async fn execute(pool: &sqlx::PgPool, statements: &str) {
    sqlx::raw_sql(AssertSqlSafe(statements.to_owned()))
        .execute(pool)
        .await
        .unwrap_or_else(|error| panic!("{statements}: {error}"));
}

// @verifies REQ-0002: migrate applies the policy state expansion on the filled schema of the previous release, which keeps reading and writing.
#[tokio::test]
async fn the_policy_state_expansion_keeps_the_previous_release_working() {
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(PREVIOUS_RELEASE, &pool)
        .await
        .expect("apply the previous release");
    execute(&pool, &OLD_POLICY.replace("{version}", "1")).await;
    execute(&pool, OLD_KEPT_ROWS).await;

    MIGRATIONS
        .run_to(STATE_EXPANSION, &pool)
        .await
        .expect("expand");
    execute(&pool, &OLD_POLICY.replace("{version}", "2")).await;
    execute(&pool, OLD_KEPT_ROWS).await;

    let kept: Vec<(String, String)> = sqlx::query_as(
        "select s.policy_version, w.policy_version
         from repository_policy_requirement_stages s
         join repository_policy_waivers w using (repository, rule_set_source, rule_set_path, rule_set_id)",
    )
    .fetch_all(&pool)
    .await
    .expect("read the kept rows as the previous release");
    assert_eq!(kept, [("1.0".to_owned(), "1.0".to_owned())]);
}

#[tokio::test]
async fn a_state_without_a_version_is_stored_with_all_its_rows() {
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(KEYED_BY_NAME, &pool)
        .await
        .expect("migrate");

    execute(&pool, STATE_WITHOUT_VERSION).await;
    execute(&pool, KEPT_ROWS_WITHOUT_VERSION).await;

    let stored: (Option<String>, String) = sqlx::query_as(
        "select s.version, t.minimum_version_key::text
         from policy_states s
         join policy_state_assignment_stages t on t.state_id = s.id",
    )
    .fetch_one(&pool)
    .await
    .expect("read the state");
    assert_eq!(stored, (None, "{2,1,0}".to_owned()));
}

// @verifies REQ-0002: migrate drops the version-keyed policy tables of the filled schema of the previous release, which keeps writing the kept rows, and the version of a copied state stays readable.
#[tokio::test]
async fn dropping_the_version_keyed_tables_keeps_the_previous_release_working() {
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(STATE_EXPANSION, &pool)
        .await
        .expect("apply the previous release");
    execute(&pool, &OLD_POLICY.replace("{version}", "1")).await;
    execute(&pool, COPIED_STATES).await;

    MIGRATIONS
        .run_to(VERSION_KEYED_REMOVAL, &pool)
        .await
        .expect("drop");
    execute(&pool, OLD_KEPT_ROWS).await;
    for statement in [
        "update repository_policy_requirement_stages
         set policy_state = (select id from policy_states)",
        "update repository_policy_waivers set policy_state = (select id from policy_states)",
    ] {
        execute(&pool, statement).await;
    }
    execute(&pool, KEPT_ROWS_WITHOUT_VERSION).await;

    let version: String = sqlx::query_scalar(
        "select p.version
         from repository_policy_requirement_stages s
         join policy_states p on p.id = s.policy_state",
    )
    .fetch_one(&pool)
    .await
    .expect("read the version of the state");
    assert_eq!(version, "1.0");
}

// @verifies REQ-0155: migrate keeps the version-keyed tables while a registration has no policy state.
#[tokio::test]
async fn a_registration_without_a_state_stops_the_removal() {
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(STATE_EXPANSION, &pool)
        .await
        .expect("apply the previous release");
    execute(&pool, &OLD_POLICY.replace("{version}", "1")).await;

    let refused = ledger::database::migrate(&pool)
        .await
        .expect_err("the registration is not copied");
    assert!(
        format!("{refused:#}").contains("without a policy state"),
        "{refused:#}"
    );

    execute(&pool, COPIED_STATES).await;
    let other_instance = ledger::database::connect(&database.url)
        .await
        .expect("connect another instance");
    ledger::database::migrate(&other_instance)
        .await
        .expect("drop once it is copied");
}

// @verifies REQ-0002: migrate drops the version columns of the filled kept rows of the previous release, which keeps writing them, and the version stays readable from the state.
#[tokio::test]
async fn dropping_the_kept_versions_keeps_the_previous_release_working() {
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(VERSION_KEYED_REMOVAL, &pool)
        .await
        .expect("apply the previous release");
    execute(
        &pool,
        "insert into policy_states
             (source, path, ref, version, commit_sha, document, digest, sender, became_current)
         values ('github.com/policies', '.', 'refs/heads/main', '1.0', repeat('a', 40), '{}',
                 'digest', 'github.com/policies', true)",
    )
    .await;
    execute(&pool, KEPT_ROWS_WITHOUT_VERSION).await;

    MIGRATIONS
        .run_to(KEYED_BY_NAME, &pool)
        .await
        .expect("contract");
    execute(&pool, KEPT_ROWS_WITHOUT_VERSION).await;

    let versions: (String, String) = sqlx::query_as(
        "select s.version, w.version
         from repository_policy_requirement_stages k
         join policy_states s on s.id = k.policy_state
         cross join repository_policy_waivers v
         join policy_states w on w.id = v.policy_state",
    )
    .fetch_one(&pool)
    .await
    .expect("read the versions of the states");
    assert_eq!(versions, ("1.0".to_owned(), "1.0".to_owned()));
}
