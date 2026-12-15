mod support {
    pub mod postgres;
}

use support::postgres::postgres;

#[tokio::test]
async fn every_pool_connection_plans_statements_with_their_parameters() {
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");

    let mode: String = sqlx::query_scalar("show plan_cache_mode")
        .fetch_one(&pool)
        .await
        .expect("show setting");

    assert_eq!(mode, "force_custom_plan");
}

#[tokio::test]
async fn every_pool_connection_runs_statements_without_jit_compilation() {
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");

    let jit: String = sqlx::query_scalar("show jit")
        .fetch_one(&pool)
        .await
        .expect("show setting");

    assert_eq!(jit, "off");
}
