use super::postgres::Postgres;
use ledger::database;
use sqlx::PgPool;

pub async fn migrated_pool(postgres: &Postgres) -> PgPool {
    let pool = database::connect(&postgres.url).await.expect("connect");
    database::migrate(&pool).await.expect("migrate");
    pool
}
