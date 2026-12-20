use crate::policy_bindings::Owner;
use crate::viewer_access::{Visibility, visible_repositories_sql};
use chrono::NaiveDate;
use serde_json::Value;
use sqlx::{PgPool, types::Json};

/// The policies bound to an owner at the end of a day, with what each required then, and the
/// first day on which a binding of the owner is recorded. An owner without a visible repository
/// has neither.
pub(crate) async fn read(
    pool: &PgPool,
    owner: &Owner,
    day: NaiveDate,
    visible: Visibility,
) -> Result<Value, sqlx::Error> {
    let Json(policies): Json<Value> = sqlx::query_scalar(concat!(
        "with visible as (",
        visible_repositories_sql!("$4", "$5"),
        "), ",
        include_str!("policies_as_of.sql")
    ))
    .bind(&owner.platform)
    .bind(&owner.host)
    .bind(&owner.name)
    .bind(visible.viewer)
    .bind(visible.max_age_seconds)
    .bind(day)
    .fetch_one(pool)
    .await?;
    Ok(policies)
}
