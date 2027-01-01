mod support {
    pub mod http_get;
    pub mod http_get_as;
    pub mod http_response;
    pub mod postgres;
}

use chrono::Utc;
use ledger::{database, http, repository_days};
use serde_json::{Value, json};
use sqlx::PgPool;
use sqlx::migrate::{Migration, Migrator};
use std::ffi::OsStr;
use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::os::unix::ffi::OsStrExt;
use std::process::{Command, Stdio};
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

/// The reason in the only record of a failed run, which exits with 1.
fn logged_failure(output: &std::process::Output) -> String {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let record: Value = serde_json::from_slice(&output.stderr).expect("one JSON record");
    assert_eq!(record["level"], "ERROR", "{record}");
    assert_eq!(record["target"], "ledger", "{record}");
    assert_eq!(record["message"], "the ledger failed", "{record}");
    record["error"].as_str().expect("a reason").to_owned()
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

// @verifies REQ-0001: the migrate subcommand expands the previous release's schema.
// @verifies REQ-0004: readiness follows the governance migrations.
#[tokio::test(flavor = "multi_thread")]
async fn governance_schema_expands_the_previous_release() {
    const V1_6_2_SCHEMA: i64 = 20_261_212_000_004;
    let postgres = postgres().await;
    let pool = database::connect(&postgres.url).await.expect("connect");
    MIGRATIONS
        .run_to(V1_6_2_SCHEMA, &pool)
        .await
        .expect("apply the v1.6.2 schema");
    sqlx::query(
        "insert into repository_monitoring (repository, mode, note, set_by, set_by_name, set_at)
         values ('github.com/acme/app', 'lenient', 'maintenance', '42', 'alice', now())",
    )
    .execute(&pool)
    .await
    .expect("write before migrating");
    let address = start_service(pool.clone()).await;
    assert_eq!(status(address, "/readyz").await, 503);

    let output = ledger(Some(&postgres.url), &["migrate"]);
    let applied: Vec<_> = MIGRATIONS
        .iter()
        .filter(|migration| migration.version > V1_6_2_SCHEMA)
        .collect();
    assert_migration_logs(&output, &applied);
    assert_eq!(status(address, "/readyz").await, 200);

    let mode: String = sqlx::query_scalar(
        "select mode from repository_monitoring join repositories on id = repository_id
         where name = 'github.com/acme/app'",
    )
    .fetch_one(&pool)
    .await
    .expect("read after migrating");
    assert_eq!(mode, "lenient");

    let indexes: Vec<String> = sqlx::query_scalar(
        "select indexrelid::regclass::text from pg_index
         where indisvalid and indexrelid in ('owner_administrator_users_by_user_idx'::regclass,
             'policy_binding_events_owner_time_idx'::regclass)
         order by 1",
    )
    .fetch_all(&pool)
    .await
    .expect("read the governance indexes");
    assert_eq!(
        indexes,
        [
            "owner_administrator_users_by_user_idx",
            "policy_binding_events_owner_time_idx",
        ]
    );

    assert_owner_administrator_storage(&pool).await;
    assert_policy_binding_storage(&pool).await;
}

async fn assert_owner_administrator_storage(pool: &PgPool) {
    sqlx::raw_sql(
        "insert into owner_administrators (platform, host, owner, coverage, read_at) values
            ('github', 'github.com', 'acme', 'known', '2026-12-13T10:00:00Z'),
            ('github', 'github.com', 'other', 'unknown', '2026-12-13T11:00:00Z');
         insert into owner_administrator_users (platform, host, owner, user_id)
            values ('github', 'github.com', 'acme', 42)",
    )
    .execute(pool)
    .await
    .expect("write known and unknown administrator snapshots");
    let snapshots: Vec<(String, Option<i64>)> = sqlx::query_as(
        "select coverage, user_id from owner_administrators
         left join owner_administrator_users using (platform, host, owner)
         where platform = 'github' and host = 'github.com'
         order by read_at",
    )
    .fetch_all(pool)
    .await
    .expect("read the administrator snapshots");
    assert_eq!(
        snapshots,
        [("known".into(), Some(42)), ("unknown".into(), None)]
    );
}

async fn assert_policy_binding_storage(pool: &PgPool) {
    sqlx::query(
        "insert into policy_binding_events
            (platform, host, owner, source, path, ref, event, actor_id, actor_name, occurred_at,
             repository_id)
         select 'github', 'github.com', 'acme', 'github.com/other/policies', 'shared',
                'refs/heads/main', event, actor_id, actor_name, occurred_at::timestamptz,
                identify_repository('github.com/other/policies')
         from (values ('bound', 42, 'alice', '2026-12-13T10:00:00Z'),
                      ('unbound', 43, 'bob', '2026-12-13T11:00:00Z'))
             as events (event, actor_id, actor_name, occurred_at)",
    )
    .execute(pool)
    .await
    .expect("append binding events for a source without registrations");
    let history: Vec<(String, i64, String)> = sqlx::query_as(
        "select event, actor_id, actor_name from policy_binding_events
         where platform = 'github' and host = 'github.com' and owner = 'acme'
           and source = 'github.com/other/policies' and path = 'shared' and ref = 'refs/heads/main'
         order by occurred_at desc, id desc",
    )
    .fetch_all(pool)
    .await
    .expect("read the binding history");
    assert_eq!(
        history,
        [
            ("unbound".into(), 43, "bob".into()),
            ("bound".into(), 42, "alice".into()),
        ]
    );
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

    let reason = logged_failure(&output);
    assert!(
        reason.starts_with("cannot apply the migrations: "),
        "{reason}"
    );
}

/// Kills the started ledger when the test ends, also when it fails.
struct Started(std::process::Child);

impl Drop for Started {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Waits longer than the 30 seconds after which the ledger retries a backfill that could not start.
async fn wait_until(what: &str, mut condition: impl AsyncFnMut() -> bool) {
    for _ in 0..900 {
        if condition().await {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("{what} within 90 seconds");
}

// @verifies REQ-0126: starting the ledger runs the backfills in the background and records their
// completion, and readiness answers while a backfill waits.
#[tokio::test(flavor = "multi_thread")]
async fn starting_the_ledger_backfills_in_the_background() {
    let postgres = postgres().await;
    let pool = database::connect(&postgres.url).await.expect("connect");
    database::migrate(&pool).await.expect("migrate");
    // The backfill of the days waits for the first daily close, which the ledger runs at the same time.
    repository_days::close_at(&pool, Utc::now())
        .await
        .expect("close the days");
    let address = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind")
        .local_addr()
        .expect("address");
    let mut held = pool.begin().await.expect("begin");
    sqlx::query("lock table backfills in access exclusive mode")
        .execute(&mut *held)
        .await
        .expect("hold back the backfills");

    let _ledger = Started(
        ledger_command(Some(&postgres.url), &[])
            .env("LEDGER_BIND_ADDR", address.to_string())
            .stderr(Stdio::null())
            .spawn()
            .expect("start the ledger"),
    );

    wait_until(
        "the ledger becomes ready while the backfill waits",
        async || {
            std::net::TcpStream::connect(address).is_ok() && status(address, "/readyz").await == 200
        },
    )
    .await;
    held.commit().await.expect("release the backfills");
    wait_until(
        "the ledger records every backfill as complete",
        async || {
            sqlx::query_scalar::<_, String>(
                "select name from backfills where completed_at is not null order by name collate \"C\"",
            )
            .fetch_all(&pool)
            .await
            .expect("read the completed backfills")
                == [
                    "commit-summaries",
                    "enabled-rule-set-completeness",
                    "policy-repositories",
                    "policy-summary-dates",
                    "repository-days",
                    "rule-result-aggregates",
                ]
        },
    )
    .await;
}

#[test]
fn the_backfill_subcommand_is_gone() {
    let output = ledger(None, &["backfill"]);

    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unrecognized subcommand"));
}

// @verifies REQ-0084: a failed migration run is logged as one error record.
#[test]
fn the_migrate_subcommand_requires_a_database_url() {
    let output = ledger(None, &["migrate"]);

    assert_eq!(logged_failure(&output), "LEDGER_DATABASE_URL must be set");
}

// @verifies REQ-0084: a start that fails after its settings were read is one error record too.
#[test]
fn a_start_that_cannot_listen_is_logged_as_json() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = taken.local_addr().expect("address").to_string();

    let output = ledger_command(Some(UNREACHABLE_DATABASE), &[])
        .env("LEDGER_BIND_ADDR", &address)
        .output()
        .expect("run the ledger");

    let reason = logged_failure(&output);
    assert!(
        reason.starts_with(&format!("cannot listen on {address}: ")),
        "{reason}"
    );
}

// @verifies REQ-0182: an empty required setting is missing, and an unreadable one is not printed.
#[test]
fn an_empty_or_unreadable_database_url_fails_the_start_by_name() {
    for (value, reason) in [
        (&b""[..], "LEDGER_DATABASE_URL must be set"),
        (b"secret\xff", "LEDGER_DATABASE_URL must be valid Unicode"),
    ] {
        let output = ledger_command(None, &[])
            .env("LEDGER_DATABASE_URL", OsStr::from_bytes(value))
            .output()
            .expect("run the ledger");

        assert_eq!(logged_failure(&output), reason);
    }
}

// @verifies REQ-0182, REQ-0190: the ledger starts with every optional setting empty. The health check covers
// the listen address, because the default port may be taken.
#[test]
fn empty_optional_settings_take_their_defaults() {
    let mut command = ledger_command(Some(UNREACHABLE_DATABASE), &[]);
    for name in [
        "LEDGER_LOG",
        "LEDGER_TIME_ZONE",
        "LEDGER_OVERVIEW_HEARTBEAT_STALE_SECONDS",
        "LEDGER_OVERVIEW_GRACE_SECONDS",
        "LEDGER_OVERVIEW_OVERDUE_STEP_SECONDS",
        "LEDGER_VIEWER_ACCESS_MAX_AGE_SECONDS",
        "LEDGER_POLICY_MAX_POLICIES",
        "LEDGER_POLICY_MAX_CLASSES",
        "LEDGER_POLICY_MAX_ASSIGNMENTS",
        "LEDGER_POLICY_MAX_STAGES",
        "LEDGER_POLICY_MAX_REPOSITORIES",
        "LEDGER_POLICY_MAX_WAIVERS",
        "LEDGER_POLICY_MAX_BINDINGS_PER_OWNER",
    ] {
        command.env(name, "");
    }
    let mut ledger = Started(
        command
            .env("LEDGER_BIND_ADDR", "127.0.0.1:0")
            .stderr(Stdio::piped())
            .spawn()
            .expect("start the ledger"),
    );
    let stderr = ledger.0.stderr.take().expect("the standard error");
    let first = BufReader::new(stderr)
        .lines()
        .next()
        .expect("a line")
        .expect("read the line");
    assert!(first.contains("the ledger is listening"), "{first}");

    let output = ledger_command(None, &["healthcheck"])
        .env("LEDGER_BIND_ADDR", "")
        .output()
        .expect("run the health check");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("LEDGER_BIND_ADDR"), "{stderr}");
}

// @verifies REQ-0190: a value under the former name of the bind address stops the start and the
// health check, and an empty one counts as unset.
#[test]
fn the_former_name_of_the_bind_address_names_the_new_one() {
    let message = "LEDGER_LISTEN_ADDRESS is no longer read, set LEDGER_BIND_ADDR instead";
    let former = |url, arguments: &[&str], value| {
        ledger_command(url, arguments)
            .env("LEDGER_BIND_ADDR", "no address")
            .env("LEDGER_LISTEN_ADDRESS", value)
            .output()
            .expect("run the ledger")
    };

    let start = former(Some(UNREACHABLE_DATABASE), &[], "127.0.0.1:0");
    assert_eq!(logged_failure(&start), message);
    let check = former(None, &["healthcheck"], "127.0.0.1:0");
    assert_eq!(check.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&check.stderr),
        format!("not ready: {message}\n")
    );

    let empty = logged_failure(&former(Some(UNREACHABLE_DATABASE), &[], ""));
    assert!(
        empty.starts_with("LEDGER_BIND_ADDR must be an address such as 0.0.0.0:8080"),
        "{empty}"
    );
}

// @verifies REQ-0084: a filter that cannot be parsed fails the start and names its variable.
#[test]
fn an_invalid_log_filter_fails_the_start() {
    let output = ledger_command(None, &["migrate"])
        .env("LEDGER_LOG", "ledger=verbose")
        .output()
        .expect("run the ledger");

    let reason = logged_failure(&output);
    assert!(
        reason.starts_with("LEDGER_LOG must be a tracing filter directive"),
        "{reason}"
    );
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
