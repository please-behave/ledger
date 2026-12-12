mod support {
    pub mod http_get;
    pub mod http_get_as;
    pub mod http_response;
    pub mod postgres;
}

use ledger::{database, http};
use serde_json::{Value, json};
use sqlx::PgPool;
use sqlx::migrate::{Migration, Migrator};
use std::net::SocketAddr;
use std::process::Command;
use support::http_get::get;
use support::postgres::postgres;
use tokio::net::TcpListener;

const UNREACHABLE_DATABASE: &str = "postgres://postgres:none@127.0.0.1:1/postgres";
const MIGRATIONS: Migrator = sqlx::migrate!();

async fn start_service(pool: PgPool) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(http::run(listener, pool));
    address
}

async fn status(address: SocketAddr, path: &'static str) -> u16 {
    tokio::task::spawn_blocking(move || get(address, path).0)
        .await
        .expect("the request finishes")
}

fn ledger_command(url: Option<&str>, arguments: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ledger"));
    command
        .args(arguments)
        .env_remove("LEDGER_DATABASE_URL")
        .env_remove("LEDGER_LOG");
    if let Some(url) = url {
        command.env("LEDGER_DATABASE_URL", url);
    }
    command
}

fn ledger(url: Option<&str>, arguments: &[&str]) -> std::process::Output {
    ledger_command(url, arguments)
        .output()
        .expect("run the ledger")
}

fn migration_logs(output: &std::process::Output) -> Vec<Value> {
    String::from_utf8_lossy(&output.stderr)
        .lines()
        .filter(|line| line.starts_with('{'))
        .map(|line| serde_json::from_str::<Value>(line).expect("a JSON log line"))
        .filter(|line| line["target"] == "ledger")
        .map(|mut line| {
            let event = line.as_object_mut().expect("a JSON object");
            for metadata in ["timestamp", "level", "target"] {
                event.remove(metadata);
            }
            line
        })
        .collect()
}

fn assert_migration_logs(output: &std::process::Output, applied: &[&Migration]) {
    assert!(output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let mut expected: Vec<_> = applied
        .iter()
        .map(|migration| {
            json!({
                "message": "applied migration",
                "version": migration.version,
                "name": migration.description,
            })
        })
        .collect();
    if applied.is_empty() {
        expected.push(json!({"message": "the schema is already up to date"}));
    }
    expected.push(json!({"message": "the migrations are applied"}));
    assert_eq!(migration_logs(output), expected);
}

// @verifies REQ-0003: liveness does not depend on the database.
#[tokio::test(flavor = "multi_thread")]
async fn healthz_answers_without_a_database() {
    let pool = database::connect_lazily(UNREACHABLE_DATABASE).expect("a lazy pool");
    let address = start_service(pool).await;

    assert_eq!(status(address, "/healthz").await, 200);
}

// @verifies REQ-0004: readiness fails without a database.
#[tokio::test(flavor = "multi_thread")]
async fn readyz_fails_when_the_database_is_unreachable() {
    let pool = database::connect_lazily(UNREACHABLE_DATABASE).expect("a lazy pool");
    let address = start_service(pool).await;

    assert_eq!(status(address, "/readyz").await, 503);
}

// @verifies REQ-0001: starting the service never migrates.
// @verifies REQ-0004: readiness follows the schema.
#[tokio::test(flavor = "multi_thread")]
async fn readyz_follows_the_schema_and_starting_never_migrates() {
    let postgres = postgres().await;
    let pool = database::connect_lazily(&postgres.url).expect("a lazy pool");
    let address = start_service(pool.clone()).await;

    assert_eq!(status(address, "/readyz").await, 503);
    let tables: i64 =
        sqlx::query_scalar("select count(*) from pg_tables where schemaname = 'public'")
            .fetch_one(&pool)
            .await
            .expect("count the tables");
    assert_eq!(tables, 0, "the service created no schema");

    database::migrate(&pool).await.expect("migrate");
    assert_eq!(status(address, "/readyz").await, 200);
}

// @verifies REQ-0004: a missing migration makes the build not ready.
#[tokio::test(flavor = "multi_thread")]
async fn readyz_fails_when_a_required_migration_is_missing() {
    let postgres = postgres().await;
    let pool = database::connect(&postgres.url).await.expect("connect");
    database::migrate(&pool).await.expect("migrate");
    sqlx::query("delete from _sqlx_migrations")
        .execute(&pool)
        .await
        .expect("forget the migrations");
    let address = start_service(pool).await;

    assert_eq!(status(address, "/readyz").await, 503);
}

// @verifies REQ-0004: readiness requires repository monitoring storage.
#[tokio::test(flavor = "multi_thread")]
async fn readyz_requires_the_monitoring_table() {
    let postgres = postgres().await;
    let pool = database::connect(&postgres.url).await.expect("connect");
    let address = start_service(pool.clone()).await;
    MIGRATIONS
        .run_to(20_261_204_000_001, &pool)
        .await
        .expect("apply the schema before repository monitoring");
    assert_eq!(status(address, "/readyz").await, 503);

    database::migrate(&pool).await.expect("migrate");
    assert_eq!(status(address, "/readyz").await, 200);
    sqlx::query("alter table repository_monitoring rename to missing_monitoring")
        .execute(&pool)
        .await
        .expect("simulate a missing table");
    assert_eq!(status(address, "/readyz").await, 503);
}

// @verifies REQ-0001: the migrate subcommand applies the schema.
// @verifies REQ-0002: report applied migrations, or that a repeat run has nothing to apply.
#[tokio::test(flavor = "multi_thread")]
async fn the_migrate_subcommand_applies_the_schema_repeatedly() {
    let postgres = postgres().await;

    let first = ledger(Some(&postgres.url), &["migrate"]);
    let second = ledger(Some(&postgres.url), &["migrate"]);

    let migrations: Vec<_> = MIGRATIONS.iter().collect();
    assert_migration_logs(&first, &migrations);
    assert_migration_logs(&second, &[]);
    let pool = database::connect(&postgres.url).await.expect("connect");
    assert!(database::schema_ready(&pool).await);
}

// @verifies REQ-0002: report only the migrations applied by this run.
#[tokio::test(flavor = "multi_thread")]
async fn the_migrate_subcommand_reports_only_the_newest_migration() {
    let postgres = postgres().await;
    let pool = database::connect(&postgres.url).await.expect("connect");
    let mut migrations = MIGRATIONS.iter().rev();
    let newest = migrations.next().expect("the newest migration");
    let previous = migrations.next().expect("the preceding migration");
    MIGRATIONS
        .run_to(previous.version, &pool)
        .await
        .expect("apply the preceding schema");

    let output = ledger(Some(&postgres.url), &["migrate"]);

    assert_migration_logs(&output, &[newest]);
    assert!(database::schema_ready(&pool).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_migrate_subcommand_fails_when_a_migration_fails() {
    let postgres = postgres().await;
    let pool = database::connect(&postgres.url).await.expect("connect");
    sqlx::query("create table attestations (id uuid)")
        .execute(&pool)
        .await
        .expect("create a table that conflicts with the first migration");

    let output = ledger(Some(&postgres.url), &["migrate"]);

    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("cannot apply the migrations"));
    assert_eq!(migration_logs(&output), Vec::<serde_json::Value>::new());
}

#[test]
fn the_migrate_subcommand_requires_a_database_url() {
    let output = ledger(None, &["migrate"]);

    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("LEDGER_DATABASE_URL"));
}

// @verifies REQ-0084: a filter that cannot be parsed fails the start and names its variable.
#[test]
fn an_invalid_log_filter_fails_the_start() {
    let output = ledger_command(None, &["migrate"])
        .env("LEDGER_LOG", "ledger=verbose")
        .output()
        .expect("run the ledger");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("LEDGER_LOG"), "{stderr}");
    assert!(!stderr.contains("LEDGER_DATABASE_URL"), "{stderr}");
}

// @verifies REQ-0084: the log filter is read from LEDGER_LOG.
#[tokio::test(flavor = "multi_thread")]
async fn a_debug_log_filter_is_accepted() {
    let postgres = postgres().await;

    let output = ledger_command(Some(&postgres.url), &["migrate"])
        .env("LEDGER_LOG", "debug")
        .output()
        .expect("run the ledger");

    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("\"level\":\"DEBUG\""),
        "{output:?}"
    );
}
