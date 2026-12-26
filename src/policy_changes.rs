use chrono::NaiveDate;
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::types::Json;
use sqlx::{FromRow, PgExecutor};

/// A later change of what the policies require of a repository, with what holds for the Rule Set
/// from that date on.
#[derive(FromRow, Serialize)]
pub(crate) struct PolicyChange {
    #[serde(skip)]
    pub repository_id: i64,
    date: NaiveDate,
    kind: String,
    set: Json<Value>,
    minimum_version: String,
    outcome: String,
    ready: bool,
}

/// The later changes of each repository in the order of their dates, each with the outcome that
/// the kept summary of that date has for its Rule Set.
pub(crate) async fn all(
    executor: impl PgExecutor<'_>,
    repositories: &[i64],
) -> Result<Vec<PolicyChange>, sqlx::Error> {
    sqlx::query_as(concat!(
        "with selected as (select unnest($1::bigint[]) as repository_id), ",
        include_str!("policy_changes.sql"),
        ", judged as (
             select c.*, coalesce((
                        select reason->>'outcome'
                        from jsonb_array_elements(s.reasons) as reason
                        where (reason->'set'->>'source', reason->'set'->>'path',
                               reason->'set'->>'id')
                              = (c.rule_set_source, c.rule_set_path, c.rule_set_id)
                    ), 'met') as outcome
             from policy_changes as c
             join repository_policy_summaries as s
               on (s.repository_id, s.applies_from) = (c.repository_id, c.day)
         )
         select repository_id, day as date, kind,
                jsonb_build_object('source', rule_set_source, 'path', rule_set_path,
                                   'id', rule_set_id) as set,
                minimum_version, outcome, outcome in ('met', 'waived') as ready
         from judged
         order by repository_id, day, rule_set_source, rule_set_path, rule_set_id, kind"
    ))
    .bind(repositories)
    .fetch_all(executor)
    .await
}

/// The earliest date after today on which the requirements of the repository change, with the
/// changes of that date.
pub(crate) async fn next(
    executor: impl PgExecutor<'_>,
    repository: i64,
) -> Result<Option<(NaiveDate, Value)>, sqlx::Error> {
    let changes = all(executor, &[repository]).await?;
    let Some(date) = changes.first().map(|change| change.date) else {
        return Ok(None);
    };
    let of_date: Vec<Value> = changes
        .iter()
        .take_while(|change| change.date == date)
        .map(|change| {
            json!({
                "kind": change.kind, "set": change.set,
                "minimum_version": change.minimum_version
            })
        })
        .collect();
    Ok(Some((date, Value::Array(of_date))))
}
