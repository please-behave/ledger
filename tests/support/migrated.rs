use super::postgres::{self, Postgres};
use ledger::database;
use sqlx::{AssertSqlSafe, PgPool};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Weak};
use tokio::sync::Mutex;

const TEMPLATE: &str = "migrated";

// Weak, because a static is never dropped: the last test that uses the server removes its container.
static SERVER: Mutex<Weak<Postgres>> = Mutex::const_new(Weak::new());
static NEXT_DATABASE: AtomicU32 = AtomicU32::new(0);

pub struct TestDatabase {
    pub url: String,
    _server: Arc<Postgres>,
}

/// A migrated database of its own on a server that the tests of one binary share.
pub async fn migrated_postgres() -> TestDatabase {
    let server = shared_server().await;
    let name = format!("test_{}", NEXT_DATABASE.fetch_add(1, Ordering::Relaxed));
    create_database(&server, &format!("{name} template {TEMPLATE}")).await;
    TestDatabase {
        url: database_url(&server, &name),
        _server: server,
    }
}

pub async fn migrated_pool(database: &TestDatabase) -> PgPool {
    database::connect(&database.url).await.expect("connect")
}

async fn shared_server() -> Arc<Postgres> {
    let mut shared = SERVER.lock().await;
    if let Some(server) = shared.upgrade() {
        return server;
    }
    let server = Arc::new(postgres::postgres().await);
    create_database(&server, TEMPLATE).await;
    let pool = database::connect(&database_url(&server, TEMPLATE))
        .await
        .expect("connect to the template");
    database::migrate(&pool).await.expect("migrate");
    pool.close().await;
    *shared = Arc::downgrade(&server);
    server
}

async fn create_database(server: &Postgres, definition: &str) {
    let pool = database::connect(&server.url).await.expect("connect");
    sqlx::raw_sql(AssertSqlSafe(format!("create database {definition}")))
        .execute(&pool)
        .await
        .expect("create the database");
    pool.close().await;
}

fn database_url(server: &Postgres, name: &str) -> String {
    let (base, _) = server.url.rsplit_once('/').expect("a database URL");
    format!("{base}/{name}")
}
