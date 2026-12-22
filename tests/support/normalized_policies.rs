use ledger::policy_normalization::{self, PolicyDocument};
use sqlx::PgPool;
use sqlx::types::Json;

/// Writes the classes, assignments, stages and waivers of every policy state that has none.
pub async fn normalize_policy_states(pool: &PgPool) -> Result<usize, sqlx::Error> {
    let stored: Vec<(i64, Json<PolicyDocument>)> = sqlx::query_as(
        "select id, document from policy_states as p
         where not exists (select 1 from policy_state_classes where state_id = p.id)
           and not exists (select 1 from policy_state_assignments where state_id = p.id)
           and not exists (select 1 from policy_state_waivers where state_id = p.id)
         order by id",
    )
    .fetch_all(pool)
    .await?;
    let mut transaction = pool.begin().await?;
    for (state, document) in &stored {
        policy_normalization::store(&mut transaction, *state, &document.0).await?;
    }
    transaction.commit().await?;
    Ok(stored.len())
}
