use chrono::TimeDelta;
use sqlx::PgPool;

/// A viewer may sign in when fresh stored access makes them a collaborator of a repository
/// whose access covers all collaborators, or an administrator of any repository.
pub(crate) async fn may_sign_in(
    pool: &PgPool,
    viewer: i64,
    max_age: TimeDelta,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "select exists (
             select 1
             from repository_access_users as person
             join repository_access as access using (platform, host, owner, name)
             join repository_inventory as inventory using (platform, host, owner, name)
             where person.user_id = $1
               and inventory.gone_at is null
               and access.read_at >= now() - make_interval(secs => $2)
               and (access.coverage = 'all' or person.administrator)
         )",
    )
    .bind(viewer)
    .bind(max_age.as_seconds_f64())
    .fetch_one(pool)
    .await
}
