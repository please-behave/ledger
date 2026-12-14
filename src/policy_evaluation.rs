use crate::viewer_access::{Visibility, visible_repositories_sql};
use serde_json::Value;
use sqlx::{PgPool, types::Json};

// The statement of a read is the `repositories` CTE followed by `policy_scope.sql`, which defines
// `active`, `members` and `scoped` from it independently of the date, a CTE `evaluation_date` of
// one row, `policy_evaluation.sql`, which defines `in_force`, `class_requirements`, `strictest` and
// `requirements` from them, and `policy_outcome.sql`, which defines `evaluated` from
// `requirements`. Any other statement that needs the evaluation for some repositories or at
// another date supplies its own `repositories` CTE (platform, host, owner, name, repository, fork,
// archived) and `evaluation_date` and includes the same files.

/// The policy state of one visible repository: its required Rule Sets with the outcomes in force
/// and the announced stages, or `None` when the viewer cannot see the repository.
pub(crate) async fn read(
    pool: &PgPool,
    repository: &str,
    visible: Visibility,
) -> Result<Option<Value>, sqlx::Error> {
    let sets: Option<Json<Value>> = sqlx::query_scalar(concat!(
        "with visible as (",
        visible_repositories_sql!("$2", "$3"),
        "), repositories as (
             select platform, host, owner, name, repository, archived, fork
             from repository_inventory
             where repository = $1 and repository in (select repository from visible)
         ), ",
        include_str!("policy_scope.sql"),
        ", evaluation_date as (select (statement_timestamp() at time zone 'utc')::date as day), ",
        include_str!("policy_evaluation.sql"),
        ", ",
        include_str!("policy_outcome.sql"),
        ", ",
        include_str!("policy_evaluation_detail.sql")
    ))
    .bind(repository)
    .bind(visible.viewer)
    .bind(visible.max_age_seconds)
    .fetch_one(pool)
    .await?;
    Ok(sets.map(|Json(sets)| sets))
}
