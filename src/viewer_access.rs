use chrono::TimeDelta;
use sqlx::PgPool;

/// A viewer may sign in when fresh stored access lists them for any repository that is not gone.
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
         )",
    )
    .bind(viewer)
    .bind(max_age.as_seconds_f64())
    .fetch_one(pool)
    .await
}

/// The repositories a viewer may read: those whose fresh stored access lists the viewer, and
/// public ones of an owner for whose other repositories the viewer is listed. A repository that is
/// not marked public is never visible through its owner.
pub(crate) async fn visible_repositories(
    pool: &PgPool,
    viewer: i64,
    max_age: TimeDelta,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "with listed as (
             select person.platform, person.host, person.owner, person.name
             from repository_access_users as person
             join repository_access as access using (platform, host, owner, name)
             where person.user_id = $1
               and access.read_at >= now() - make_interval(secs => $2)
         )
         select inventory.repository
         from repository_inventory as inventory
         where exists (
                   select 1 from listed
                   where (listed.platform, listed.host, listed.owner, listed.name)
                       = (inventory.platform, inventory.host, inventory.owner, inventory.name)
               )
            or (coalesce(inventory.public, false)
                and exists (
                    select 1
                    from listed
                    join repository_inventory as related
                      using (platform, host, owner, name)
                    where (listed.platform, listed.host, listed.owner)
                        = (inventory.platform, inventory.host, inventory.owner)
                      and related.gone_at is null
                ))",
    )
    .bind(viewer)
    .bind(max_age.as_seconds_f64())
    .fetch_all(pool)
    .await
}
