mod support {
    pub mod postgres;
}

use sqlx::migrate::Migrator;
use sqlx::{AssertSqlSafe, PgPool};
use support::postgres::postgres;

const MIGRATIONS: Migrator = sqlx::migrate!();
const PREVIOUS_RELEASE: i64 = 20_270_101_000_000;
const RECORDS: [&str; 9] = [
    "attestations",
    "commit_links",
    "pushes",
    "push_commits",
    "release_facts",
    "deployment_events",
    "repository_monitoring_events",
    "repository_head_observations",
    "repository_property_history",
];
// One record of each kind for the repository {name}, as the previous release writes it.
const WRITE: &str = "
    insert into attestations
        (id, sender, repository, commit_sha, execution_points, overall, schema_version, document)
    values (gen_random_uuid(), 'ci', 'github.com/owner/{name}', repeat('a', 40), array['check'],
            'PASS', 1, '{}');
    insert into commit_links (run_id, repository, sender, commit_sha)
    values (gen_random_uuid(), 'github.com/owner/{name}', 'ci', repeat('a', 40));
    with push as (
        insert into pushes (repository, sender) values ('github.com/owner/{name}', 'ci') returning id
    )
    insert into push_commits (push_id, repository, position, commit_sha)
    select id, 'github.com/owner/{name}', 0, repeat('a', 40) from push;
    insert into release_facts (repository, version, commit_sha, sender, auth_method)
    values ('github.com/owner/{name}', gen_random_uuid()::text, repeat('a', 40), 'ci', 'api_key');
    insert into deployment_targets (owner, name) values ('ci', 'production') on conflict do nothing;
    insert into deployment_events (sender, target_name, repository, version, auth_method)
    values ('ci', 'production', 'github.com/owner/{name}', '1.0.0', 'api_key');
    insert into repository_monitoring_events (repository, event, actor_id, actor_name, occurred_at)
    values ('github.com/owner/{name}', 'clear', '1', 'Example', now());
    insert into repository_head_observations
        (platform, host, owner, name, sender, branch, commit_sha, committed_at, observed_at)
    values ('github', 'github.com', 'owner', '{name}', 'collector', 'main', repeat('a', 40), now(),
            clock_timestamp());
    insert into repository_property_history
        (platform, host, owner, name, properties, coverage, observed_at)
    values ('github', 'github.com', 'owner', '{name}', '{}', 'known', now())";

async fn write(pool: &PgPool, name: &str) {
    sqlx::raw_sql(AssertSqlSafe(WRITE.replace("{name}", name)))
        .execute(pool)
        .await
        .expect("write one record of each kind");
}

async fn identities(pool: &PgPool, table: &str) -> Vec<Option<i64>> {
    let name = if table.starts_with("repository_property") {
        "host || '/' || owner || '/' || name"
    } else {
        "repository"
    };
    sqlx::query_scalar(AssertSqlSafe(format!(
        "select repository_id from {table} order by {name}, repository_id nulls first"
    )))
    .fetch_all(pool)
    .await
    .expect("read the identities")
}

// @verifies REQ-0002, REQ-0187: migrate adds the identities to the filled schema of the previous release, which keeps writing, and every kind of record of one name gets the same repository.
#[tokio::test]
async fn every_record_written_after_the_expansion_names_its_repository() {
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(PREVIOUS_RELEASE, &pool)
        .await
        .expect("apply the previous release");
    write(&pool, "first").await;

    ledger::database::migrate(&pool).await.expect("expand");
    write(&pool, "first").await;
    write(&pool, "second").await;

    let known: Vec<(String, i64)> =
        sqlx::query_as("select name, repository_id from repository_names order by name")
            .fetch_all(&pool)
            .await
            .expect("read the names");
    let [(first, first_id), (second, second_id)] = &known[..] else {
        panic!("two repositories: {known:?}");
    };
    assert_eq!(
        [first, second],
        ["github.com/owner/first", "github.com/owner/second"]
    );
    assert_ne!(first_id, second_id);
    for table in RECORDS {
        assert_eq!(
            identities(&pool, table).await,
            [None, Some(*first_id), Some(*second_id)],
            "{table}"
        );
    }
}

// @verifies REQ-0187: a record goes to the repository that its name leads to, whatever that one is called now.
#[tokio::test]
async fn a_former_name_leads_to_its_repository() {
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    ledger::database::migrate(&pool).await.expect("migrate");
    sqlx::raw_sql(
        "insert into repositories (name) values ('github.com/owner/after');
         insert into repository_names (name, repository_id)
         select 'github.com/owner/' || former.name, id
         from repositories, unnest(array['before', 'after']) as former (name)",
    )
    .execute(&pool)
    .await
    .expect("a renamed repository");

    write(&pool, "before").await;
    write(&pool, "after").await;

    let count: i64 = sqlx::query_scalar("select count(*) from repositories")
        .fetch_one(&pool)
        .await
        .expect("count the repositories");
    assert_eq!(count, 1);
}

// @verifies REQ-0187: records of an unknown name that arrive at the same time create one repository.
#[tokio::test(flavor = "multi_thread")]
async fn simultaneous_records_of_an_unknown_name_share_one_repository() {
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    ledger::database::migrate(&pool).await.expect("migrate");

    let writes: Vec<_> = (0..8)
        .map(|_| {
            let pool = pool.clone();
            tokio::spawn(async move {
                sqlx::query(
                    "insert into commit_links (run_id, repository, sender, commit_sha)
                     select gen_random_uuid(), 'github.com/owner/new', 'ci', repeat('a', 40)
                     from generate_series(1, 20)",
                )
                .execute(&pool)
                .await
                .expect("write the links");
            })
        })
        .collect();
    for write in writes {
        write.await.expect("the write finishes");
    }

    let counts: (i64, i64, i64) = sqlx::query_as(
        "select (select count(*) from repositories), count(distinct repository_id), count(repository_id)
         from commit_links",
    )
    .fetch_one(&pool)
    .await
    .expect("count the identities");
    assert_eq!(counts, (1, 1, 160));
}
