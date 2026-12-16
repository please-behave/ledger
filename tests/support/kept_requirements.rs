use ledger::config::OverviewConfig;
use ledger::policy_requirements::{self, Selection};
use sqlx::PgPool;

/// Recomputes the kept requirements and summaries of every repository in the inventory.
pub async fn keep_policy_requirements(pool: &PgPool) -> Result<(), sqlx::Error> {
    let owners: Vec<(String, String, String)> = sqlx::query_as(
        "select distinct platform, host, owner from repository_inventory order by 1, 2, 3",
    )
    .fetch_all(pool)
    .await?;
    for (platform, host, owner) in &owners {
        let mut transaction = pool.begin().await?;
        policy_requirements::keep(
            &mut transaction,
            &Selection::Owner {
                platform,
                host,
                owner,
            },
            &OverviewConfig::default(),
        )
        .await?;
        transaction.commit().await?;
    }
    Ok(())
}
