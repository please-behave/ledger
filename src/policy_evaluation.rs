use crate::viewer_access::{Visibility, visible_repositories_sql};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::{PgPool, types::Json};

// The statement of a read is the `repositories` CTE followed by `policy_members.sql`, which defines
// `active` and `members` from it independently of the date, `policy_scope.sql`, which defines
// `scoped` from them, a CTE `evaluation_date` of one row, `policy_evaluation.sql`, which defines
// `in_force`, `class_requirements`, `strictest` and `requirements` from them, and `policy_outcome.sql`, which defines `evaluated` from
// `requirements`. Any other statement that needs the evaluation for some repositories or at
// another date supplies its own `repositories` CTE (platform, host, owner, repository_id, fork,
// archived) and `evaluation_date` and includes the same files.

/// The policy state of one visible repository: its required Rule Sets with the outcomes in force
/// and the announced stages, and the check attestation they rest on, or `None` when the viewer
/// cannot see the repository.
pub(crate) async fn read(
    pool: &PgPool,
    repository: &str,
    visible: Visibility,
) -> Result<Option<(Value, Value)>, sqlx::Error> {
    let row: PolicyRow = sqlx::query_as(concat!(
        "with visible as (",
        visible_repositories_sql!("$2", "$3"),
        "), repositories as (
             select platform, host, owner, repository_id,
                    archived or gone_at is not null as archived, fork
             from repository_inventory
             where repository_id = (select repository_id from repository_names where name = $1)
               and repository_id in (select repository_id from visible)
         ), ",
        include_str!("policy_members.sql"),
        ", ",
        include_str!("policy_scope.sql"),
        ", evaluation_date as (select statement_timestamp()::date as day), ",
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
    let latest_check = row
        .check_id
        .zip(row.check_commit)
        .zip(row.check_overall.zip(row.check_received_at))
        .map(|((id, commit), (overall, received_at))| {
            json!({ "id": id, "commit": commit, "overall": overall, "received_at": received_at })
        });
    Ok(row
        .sets
        .map(|Json(sets)| (sets, latest_check.unwrap_or(Value::Null))))
}

#[derive(sqlx::FromRow)]
struct PolicyRow {
    sets: Option<Json<Value>>,
    check_id: Option<String>,
    check_commit: Option<String>,
    check_overall: Option<String>,
    check_received_at: Option<DateTime<Utc>>,
}
