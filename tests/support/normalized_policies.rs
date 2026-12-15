use ledger::policy_normalization::{self, PolicyDocument};
use sqlx::PgPool;
use sqlx::types::Json;

/// Writes the normalized rows of every stored policy registration that has none.
pub async fn normalize_policy_registrations(pool: &PgPool) -> Result<usize, sqlx::Error> {
    let stored: Vec<(String, String, String, String, Json<PolicyDocument>)> = sqlx::query_as(
        "select source, path, ref, version, document from policy_registrations r
         where not exists (
                   select 1 from policy_classes c
                   where (c.source, c.path, c.ref, c.version_key)
                       = (r.source, r.path, r.ref, r.version_key))
           and not exists (
                   select 1 from policy_assignments a
                   where (a.source, a.path, a.ref, a.version_key)
                       = (r.source, r.path, r.ref, r.version_key))
           and not exists (
                   select 1 from policy_waivers w
                   where (w.source, w.path, w.ref, w.version_key)
                       = (r.source, r.path, r.ref, r.version_key))
         order by source, path, ref, version_key",
    )
    .fetch_all(pool)
    .await?;
    let mut transaction = pool.begin().await?;
    for (source, path, branch_ref, version, document) in &stored {
        policy_normalization::store(
            &mut transaction,
            source,
            path,
            branch_ref,
            version,
            &document.0,
        )
        .await?;
    }
    transaction.commit().await?;
    Ok(stored.len())
}
