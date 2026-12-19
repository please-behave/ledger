use crate::policy_bindings::Owner;
use crate::viewer_access::{Visibility, visible_repositories_sql};
use serde_json::Value;
use sqlx::{PgPool, types::Json};

// The statement is the `repositories` CTE of the visible repositories of one owner followed by
// `policy_members.sql` and `policy_scope.sql` for the active bindings, the classes and their
// members, `kept_stages`, the kept requirement stages of the repositories that are not archived,
// `selected`, the assignments of those bindings, `policy_assignment_state.sql`, which reads the kept requirements of the
// repositories in scope, `policy_outcome.sql` for the outcome against each assignment, and
// `policy_summary.sql`, which counts them.

/// The bound policies of an owner with the compliance of the repositories the viewer can see, per
/// assignment. An owner without a visible repository has no policies.
pub(crate) async fn read(
    pool: &PgPool,
    owner: &Owner,
    visible: Visibility,
) -> Result<Value, sqlx::Error> {
    let Json(policies): Json<Value> = sqlx::query_scalar(concat!(
        "with visible as (",
        visible_repositories_sql!("$4", "$5"),
        "), repositories as (
             select platform, host, owner, name, repository, archived, fork
             from repository_inventory
             where (platform, host, owner) = ($1, $2, $3)
               and repository in (select repository from visible)
         ), ",
        include_str!("policy_members.sql"),
        ", ",
        include_str!("policy_scope.sql"),
        ", kept_stages as materialized (
             -- An owner has few repositories, so their stages are read by key. The planner would
             -- scan all stages from a few hundred repositories on.
             select s.*
             from repository_policy_requirement_stages as s
             where s.repository = any (array(select repository from repositories where not archived))
         ), selected as materialized (
             select a.source as policy_source, a.path as policy_path, a.ref as policy_ref,
                    g.position as assignment
             from active as a
             join policy_assignments as g
               on (g.source, g.path, g.ref, g.version_key) = (a.source, a.path, a.ref, a.version_key)
         ), ",
        include_str!("policy_assignment_state.sql"),
        ", ",
        include_str!("policy_outcome.sql"),
        ", ",
        include_str!("policy_summary.sql")
    ))
    .bind(&owner.platform)
    .bind(&owner.host)
    .bind(&owner.name)
    .bind(visible.viewer)
    .bind(visible.max_age_seconds)
    .fetch_one(pool)
    .await?;
    Ok(policies)
}
