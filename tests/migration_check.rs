mod support {
    pub mod postgres;
}

use ledger::{database, http, migration_checks};
use serde_json::Value;
use sqlx::migrate::Migrator;
use sqlx::{AssertSqlSafe, PgPool};
use std::net::TcpListener;
use std::process::{Command, Output};
use std::time::{Duration, Instant};
use support::postgres::postgres;

const MIGRATIONS: Migrator = sqlx::migrate!();
const BEFORE_POLICY_STATES: i64 = 20_261_227_000_001;
const POLICY_STATES: i64 = 20_261_228_000_005;
const COMPATIBLE: i64 = POLICY_STATES;
const INDEX: i64 = 20_261_231_000_001;
const REPEATABLE: i64 = 20_261_227_000_001;
const CONTRACTING: i64 = 20_261_229_000_000;
const UNREACHABLE_DATABASE: &str = "postgres://ledger:ledger@127.0.0.1:1/ledger";
const REGISTRATION: &str = "
    insert into policy_registrations (source, path, ref, version, commit_sha, document, digest, sender)
    values ('github.com/policies', '.', 'refs/heads/main', '1.0', repeat('a', 40), '{}', 'digest',
            'github.com/policies')";
const CONVERTED_STATE: &str = "
    insert into policy_states
        (source, path, ref, version, commit_sha, document, digest, sender, registered_at,
         became_current)
    select source, path, ref, version, commit_sha, document, digest, sender, registered_at, true
    from policy_registrations";
// Harmless migrations that contain one of the guarded words, each with the reason.
const HARMLESS: [(i64, &str); 1] = [(
    20_270_104_000_001,
    "a trigger fills the column for the release before",
)];

fn ledger(database_url: &str, arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ledger"))
        .args(arguments)
        .env("LEDGER_DATABASE_URL", database_url)
        .env_remove("LEDGER_LOG")
        .output()
        .expect("run the ledger")
}

fn healthcheck(port: u16) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ledger"))
        .arg("healthcheck")
        .env("LEDGER_BIND_ADDR", format!("0.0.0.0:{port}"))
        .env_remove("LEDGER_DATABASE_URL")
        .output()
        .expect("run the health check")
}

fn log_lines(output: &Output) -> Vec<Value> {
    String::from_utf8_lossy(&output.stderr)
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|line| line["target"] == "ledger")
        .collect()
}

fn pending(output: &Output) -> Vec<(i64, bool)> {
    log_lines(output)
        .iter()
        .filter(|line| line["message"] == "pending migration")
        .map(|line| {
            assert!(line["name"].is_string(), "{line}");
            (
                line["version"].as_i64().expect("a version"),
                line["contracting"].as_bool().expect("a flag"),
            )
        })
        .collect()
}

async fn execute(pool: &PgPool, statements: &str) {
    sqlx::raw_sql(AssertSqlSafe(statements.to_owned()))
        .execute(pool)
        .await
        .expect("execute the statements");
}

async fn schema_and_migrations(pool: &PgPool) -> (Vec<String>, Vec<String>) {
    let columns = sqlx::query_scalar(
        "select table_name || '.' || column_name || ' ' || data_type || ' ' || is_nullable
         from information_schema.columns where table_schema = 'public' order by 1",
    )
    .fetch_all(pool)
    .await
    .expect("read the columns");
    let exists: bool = sqlx::query_scalar("select to_regclass('_sqlx_migrations') is not null")
        .fetch_one(pool)
        .await
        .expect("read the catalog");
    let applied = if exists {
        sqlx::query_scalar("select m::text from _sqlx_migrations as m order by version")
            .fetch_all(pool)
            .await
            .expect("read the migrations")
    } else {
        Vec::new()
    };
    (columns, applied)
}

/// Makes one applied migration pending again, so that a case does not depend on later migrations.
async fn forget(pool: &PgPool, version: i64) {
    sqlx::query("delete from _sqlx_migrations where version = $1")
        .bind(version)
        .execute(pool)
        .await
        .expect("forget the migration");
}

async fn applied_count(pool: &PgPool) -> i64 {
    sqlx::query_scalar("select count(*) from _sqlx_migrations")
        .fetch_one(pool)
        .await
        .expect("count the migrations")
}

// @verifies REQ-0172: an empty database, pending contracting and compatible migrations, none
// pending and an unknown one have their exit codes, and nothing changes.
#[tokio::test(flavor = "multi_thread")]
async fn the_check_reports_what_is_pending_and_changes_nothing() {
    let server = postgres().await;
    let pool = database::connect(&server.url).await.expect("connect");

    let empty = ledger(&server.url, &["migrate", "--check"]);
    assert_eq!(empty.status.code(), Some(10), "{empty:?}");
    assert_eq!(pending(&empty).len(), MIGRATIONS.iter().count());
    assert_eq!(schema_and_migrations(&pool).await, (vec![], vec![]));

    database::migrate(&pool).await.expect("migrate");
    let current = ledger(&server.url, &["migrate", "--check"]);
    assert_eq!(current.status.code(), Some(0), "{current:?}");
    assert_eq!(pending(&current), []);

    forget(&pool, COMPATIBLE).await;
    let compatible = ledger(&server.url, &["migrate", "--check"]);
    assert_eq!(compatible.status.code(), Some(10), "{compatible:?}");
    assert_eq!(pending(&compatible), [(COMPATIBLE, false)]);

    forget(&pool, CONTRACTING).await;
    let before = schema_and_migrations(&pool).await;
    let contracting = ledger(&server.url, &["migrate", "--check"]);
    assert_eq!(contracting.status.code(), Some(11), "{contracting:?}");
    assert_eq!(
        pending(&contracting),
        [(COMPATIBLE, false), (CONTRACTING, true)]
    );
    let summary = log_lines(&contracting).pop().expect("a summary");
    assert_eq!(
        (summary["pending"].as_u64(), summary["contracting"].as_u64()),
        (Some(2), Some(1))
    );
    assert_eq!(schema_and_migrations(&pool).await, before);

    execute(
        &pool,
        "insert into _sqlx_migrations (version, description, success, checksum, execution_time)
         values (99999999999999, 'later', true, ''::bytea, 0)",
    )
    .await;
    let unknown = ledger(&server.url, &["migrate", "--check"]);
    assert_eq!(unknown.status.code(), Some(1), "{unknown:?}");
    assert!(
        String::from_utf8_lossy(&unknown.stderr).contains("this build does not know"),
        "{unknown:?}"
    );
}

// @verifies REQ-0172: a check that cannot read the database fails.
#[test]
fn the_check_fails_without_a_database() {
    let output = ledger(UNREACHABLE_DATABASE, &["migrate", "--check"]);

    assert_eq!(output.status.code(), Some(1), "{output:?}");
}

// @verifies REQ-0174: nothing is applied until ledger 2 has converted the registrations.
#[tokio::test(flavor = "multi_thread")]
async fn unconverted_registrations_refuse_every_migration_until_converted() {
    let server = postgres().await;
    let pool = database::connect(&server.url).await.expect("connect");
    MIGRATIONS
        .run_to(BEFORE_POLICY_STATES, &pool)
        .await
        .expect("apply the schema of release 1");
    execute(&pool, REGISTRATION).await;

    for reached in [BEFORE_POLICY_STATES, POLICY_STATES] {
        MIGRATIONS.run_to(reached, &pool).await.expect("expand");
        let applied = applied_count(&pool).await;

        let refused = ledger(&server.url, &["migrate"]);

        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        let message = String::from_utf8_lossy(&refused.stderr);
        for part in [
            "ghcr.io/please-behave/ledger:v2.0.0",
            "stop all instances of ledger 1 before any ledger 3 migrates, and those of ledger 2 \
             before ledger 3.1.0 or later migrates",
        ] {
            assert_eq!(message.matches(part).count(), 1, "{message}");
        }
        assert!(
            !message.contains("error returned from database"),
            "{message}"
        );
        assert_eq!(applied_count(&pool).await, applied);
    }

    execute(&pool, CONVERTED_STATE).await;
    let updated = ledger(&server.url, &["migrate"]);
    assert!(updated.status.success(), "{updated:?}");
    assert!(database::schema_ready(&pool).await);
}

// @verifies REQ-0002: a lock that another session holds for a moment does not fail the migration
#[tokio::test(flavor = "multi_thread")]
async fn a_short_lock_delays_the_migration() {
    let server = postgres().await;
    let pool = database::connect(&server.url).await.expect("connect");
    database::migrate(&pool).await.expect("migrate");
    forget(&pool, REPEATABLE).await;
    let mut other_session = pool.begin().await.expect("begin");
    sqlx::query("lock table attestations in access exclusive mode")
        .execute(&mut *other_session)
        .await
        .expect("lock the table");

    let url = server.url.clone();
    let migration = tokio::task::spawn_blocking(move || ledger(&url, &["migrate"]));
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!migration.is_finished(), "the lock must still be held");
    other_session.commit().await.expect("release the lock");

    let migrated = migration.await.expect("run the migration");
    assert!(migrated.status.success(), "{migrated:?}");
    let log = String::from_utf8_lossy(&migrated.stderr);
    assert!(
        log.contains("another session holds a lock, trying again"),
        "{log}"
    );
    assert!(database::schema_ready(&pool).await);
}

// @verifies REQ-0002: an interrupted index migration, whose index is there but not recorded
#[tokio::test(flavor = "multi_thread")]
async fn an_interrupted_index_migration_is_repeated() {
    let server = postgres().await;
    let pool = database::connect(&server.url).await.expect("connect");
    database::migrate(&pool).await.expect("migrate");
    forget(&pool, INDEX).await;
    execute(
        &pool,
        "update pg_index set indisvalid = false
         where indexrelid = 'attestations_delivery_idx'::regclass",
    )
    .await;

    let migrated = ledger(&server.url, &["migrate"]);

    assert!(migrated.status.success(), "{migrated:?}");
    let valid: bool = sqlx::query_scalar(
        "select indisvalid from pg_index
         where indexrelid = 'attestations_delivery_idx'::regclass",
    )
    .fetch_one(&pool)
    .await
    .expect("read the index");
    assert!(valid);
    assert!(database::schema_ready(&pool).await);
}

// An index migration in another form would not be repeated after an interruption.
#[test]
fn every_migration_outside_a_transaction_creates_one_index() {
    for migration in MIGRATIONS.iter().filter(|migration| migration.no_tx) {
        assert!(
            migration_checks::concurrently_created_index(migration.sql.as_str()).is_some(),
            "{}: start with `create index concurrently <name>`",
            migration.version
        );
    }
}

// @verifies REQ-0173: a migration that removes, renames or requires is listed or excused.
#[test]
fn every_contracting_migration_is_listed() {
    let unlisted: Vec<i64> = MIGRATIONS
        .iter()
        .filter(|migration| {
            let sql = migration.sql.as_str().to_lowercase();
            let sql = sql.split_whitespace().collect::<Vec<_>>().join(" ");
            ["drop table", "drop column", "rename", "set not null"]
                .iter()
                .any(|statement| sql.contains(statement))
        })
        .map(|migration| migration.version)
        .filter(|version| {
            migration_checks::oldest_running_release(*version).is_none()
                && !HARMLESS.iter().any(|(harmless, _)| harmless == version)
        })
        .collect();

    assert!(
        unlisted.is_empty(),
        "the migrations {unlisted:?} drop, rename or require something: add each to \
         migrations/contracting.txt with the oldest release whose instances may still run \
         while it is applied, or to HARMLESS in this test with the reason"
    );
}

// @verifies REQ-0174: ledger 2 may run while 3.0.0 migrates, and only ledger 3 from 3.1.0 on.
#[test]
fn the_oldest_running_release_of_each_drop_is_known() {
    assert_eq!(
        [20_261_229_000_000, 20_261_230_000_000].map(migration_checks::oldest_running_release),
        [Some("2.0.0"), Some("3.0.0")]
    );
}

// @verifies REQ-0172: the help names every exit code of the check.
#[test]
fn the_help_of_the_check_names_its_exit_codes() {
    let help = ledger(UNREACHABLE_DATABASE, &["migrate", "--check", "--help"]);

    let text = String::from_utf8_lossy(&help.stdout);
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    for part in [
        "with 0 when",
        "10 when",
        "11 when",
        "1 when the check failed",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
}

// @verifies REQ-0175: a ready instance passes, a missing migration does not.
#[tokio::test(flavor = "multi_thread")]
async fn the_health_check_follows_the_readiness_of_the_instance() {
    let server = postgres().await;
    let pool = database::connect(&server.url).await.expect("connect");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listen");
    let port = listener.local_addr().expect("address").port();
    tokio::spawn(http::run(listener, pool.clone()));
    let check = || async move {
        tokio::task::spawn_blocking(move || healthcheck(port))
            .await
            .expect("the check finishes")
    };

    let missing = check().await;
    assert_eq!(missing.status.code(), Some(1), "{missing:?}");
    let message = String::from_utf8_lossy(&missing.stderr);
    assert_eq!(message.lines().count(), 1, "{message}");
    assert!(message.contains("status 503"), "{message}");

    database::migrate(&pool).await.expect("migrate");
    let ready = check().await;
    assert_eq!(ready.status.code(), Some(0), "{ready:?}");
    assert!(ready.stderr.is_empty(), "{ready:?}");
}

// @verifies REQ-0175: no listener and a silent one fail, the latter after two seconds.
#[test]
fn the_health_check_fails_without_an_answer() {
    let silent = TcpListener::bind("127.0.0.1:0").expect("listen");
    let port = silent.local_addr().expect("address").port();
    let started = Instant::now();

    let unanswered = healthcheck(port);

    assert!(started.elapsed() >= Duration::from_secs(2));
    assert_eq!(unanswered.status.code(), Some(1), "{unanswered:?}");
    assert!(
        String::from_utf8_lossy(&unanswered.stderr).contains("no answer within 2 seconds"),
        "{unanswered:?}"
    );

    drop(silent);
    let refused = healthcheck(port);
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert_eq!(
        String::from_utf8_lossy(&refused.stderr).lines().count(),
        1,
        "{refused:?}"
    );
}
