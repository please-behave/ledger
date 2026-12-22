use crate::policy_normalization::{self, PolicyDocument};
use sqlx::{FromRow, PgPool, types::Json};

/// The registrations one transaction of the copy covers.
const BATCH: i64 = 100;

// A registration became current unless a higher version of its source was registered by then.
const NOT_COPIED: &str = "
    select source, path, ref, version, commit_sha, document, digest, sender, registered_at,
           not exists (
               select 1 from policy_registrations as higher
               where (higher.source, higher.path, higher.ref) = (r.source, r.path, r.ref)
                 and higher.registered_at <= r.registered_at
                 and higher.version_key > r.version_key
           ) as became_current
    from policy_registrations as r
    where not exists (
        select 1 from policy_states as s
        where (s.source, s.path, s.ref) = (r.source, r.path, r.ref)
          and s.registered_at = r.registered_at and s.digest = r.digest
    )
    order by registered_at, source, path, ref, version_key
    limit $1";

#[derive(FromRow)]
struct Registration {
    source: String,
    path: String,
    #[sqlx(rename = "ref")]
    branch_ref: String,
    version: String,
    commit_sha: String,
    document: Json<PolicyDocument>,
    digest: String,
    sender: String,
    registered_at: chrono::DateTime<chrono::Utc>,
    became_current: bool,
}

/// Copies every stored policy registration that has no policy state into one, in batches of one
/// transaction each, and returns how many it copied.
pub async fn copy_registrations(pool: &PgPool) -> Result<usize, sqlx::Error> {
    let mut copied = 0;
    loop {
        let mut transaction = pool.begin().await?;
        sqlx::query("select pg_advisory_xact_lock(hashtextextended('policy-state-copy', 0))")
            .execute(&mut *transaction)
            .await?;
        let registrations: Vec<Registration> = sqlx::query_as(NOT_COPIED)
            .bind(BATCH)
            .fetch_all(&mut *transaction)
            .await?;
        if registrations.is_empty() {
            return Ok(copied);
        }
        for registration in &registrations {
            let state: i64 = sqlx::query_scalar(
                "insert into policy_states
                 (source, path, ref, version, commit_sha, document, digest, sender,
                  registered_at, became_current)
                 values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
                 returning id",
            )
            .bind(&registration.source)
            .bind(&registration.path)
            .bind(&registration.branch_ref)
            .bind(&registration.version)
            .bind(&registration.commit_sha)
            .bind(&registration.document)
            .bind(&registration.digest)
            .bind(&registration.sender)
            .bind(registration.registered_at)
            .bind(registration.became_current)
            .fetch_one(&mut *transaction)
            .await?;
            policy_normalization::store(&mut transaction, state, &registration.document).await?;
        }
        transaction.commit().await?;
        copied += registrations.len();
    }
}
