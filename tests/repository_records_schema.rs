mod support {
    pub mod postgres;
}

use sqlx::migrate::Migrator;
use sqlx::{AssertSqlSafe, PgPool};
use support::postgres::postgres;

const MIGRATIONS: Migrator = sqlx::migrate!();
const PREVIOUS_RELEASE: i64 = 20_270_101_000_000;
/// The last schema whose triggers identify the records of a release that writes no identity.
const KEYED_BY_NAME: i64 = 20_270_102_000_001;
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

    MIGRATIONS
        .run_to(KEYED_BY_NAME, &pool)
        .await
        .expect("expand");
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

// @verifies REQ-0187: every kind of record requires a repository.
#[tokio::test]
async fn a_record_without_a_repository_is_rejected() {
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    ledger::database::migrate(&pool).await.expect("migrate");

    let optional: Vec<String> = sqlx::query_scalar(
        "select attrelid::regclass::text from pg_attribute
         where attname = 'repository_id' and not attnotnull and attrelid::regclass::text = any($1)",
    )
    .bind(&RECORDS[..])
    .fetch_all(&pool)
    .await
    .expect("read the columns");
    assert_eq!(optional, Vec::<String>::new());
}

// @verifies REQ-0187: a name leads to one repository, a former one to the repository that had it, and an unknown one that arrives several times at once creates one.
#[tokio::test(flavor = "multi_thread")]
async fn a_name_identifies_one_repository() {
    const IDENTIFY: &str = "select identify_repository('github.com/owner/' || $1)";
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    ledger::database::migrate(&pool).await.expect("migrate");
    let renamed: i64 = sqlx::query_scalar(
        "with renamed as (
             insert into repositories (name) values ('github.com/owner/after') returning id
         )
         insert into repository_names (name, repository_id)
         select 'github.com/owner/before', id from renamed returning repository_id",
    )
    .fetch_one(&pool)
    .await
    .expect("a renamed repository");
    let known: i64 = sqlx::query_scalar(IDENTIFY)
        .bind("before")
        .fetch_one(&pool)
        .await
        .expect("identify the former name");
    assert_eq!(known, renamed);

    let writes: Vec<_> = (0..8)
        .map(|_| {
            let pool = pool.clone();
            tokio::spawn(async move {
                sqlx::query_scalar::<_, i64>(IDENTIFY)
                    .bind("new")
                    .fetch_one(&pool)
                    .await
                    .expect("identify the unknown name")
            })
        })
        .collect();
    let mut identities = Vec::new();
    for write in writes {
        identities.push(write.await.expect("the write finishes"));
    }
    identities.dedup();
    assert_eq!(identities.len(), 1);
}
