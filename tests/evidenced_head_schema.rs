mod support {
    pub mod postgres;
}

use sqlx::migrate::Migrator;
use support::postgres::postgres;

const MIGRATIONS: Migrator = sqlx::migrate!();
/// The last schema that keys state by the name of a repository, which the statements here use.
const KEYED_BY_NAME: i64 = 20_270_102_000_001;
const PREVIOUS_RELEASE: i64 = 20_261_214_000_002;
const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
const INSERT: &str = "
    insert into repository_current_evidenced_heads
        (platform, host, owner, name, branch, commit_sha, observed_at)
    values ('github', 'github.com', 'owner', 'name', 'main',
            '0123456789abcdef0123456789abcdef01234567', now())";

// @verifies REQ-0002: migrate applies the evidenced head expansion on the schema of the previous release.
#[tokio::test]
async fn the_evidenced_head_expansion_applies_to_the_previous_release_and_accepts_plain_sql() {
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
    sqlx::raw_sql(INSERT)
        .execute(&pool)
        .await
        .expect("write the evidenced head");

    let head: (String, String, String) = sqlx::query_as(
        "select repository, branch, commit_sha from repository_current_evidenced_heads",
    )
    .fetch_one(&pool)
    .await
    .expect("read the evidenced head");
    assert_eq!(
        head,
        ("github.com/owner/name".into(), "main".into(), SHA.into())
    );
}

#[tokio::test]
async fn a_repository_has_one_evidenced_head() {
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(KEYED_BY_NAME, &pool)
        .await
        .expect("migrate");
    sqlx::raw_sql(INSERT).execute(&pool).await.expect("first");

    let second = sqlx::raw_sql(INSERT).execute(&pool).await;

    assert!(
        second.is_err(),
        "a second row for the repository is rejected"
    );
}
