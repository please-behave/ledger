use serde::Serialize;
use serde_json::Value;
use sqlx::types::Json;
use sqlx::{FromRow, PgConnection};
use std::collections::HashMap;

/// The most rules or members that an entry of the overview names; it states how many there are.
const MAX_NAMED: i32 = 10;

/// The first of some rules, with the number of all of them.
#[derive(Serialize)]
pub(crate) struct Named {
    total: i64,
    entries: Json<Value>,
}

impl Named {
    pub(crate) fn none() -> Self {
        Self {
            total: 0,
            entries: Json(Value::Array(Vec::new())),
        }
    }
}

#[derive(FromRow)]
struct NamedRow<Key: Send + Unpin> {
    key: Key,
    total: i64,
    entries: Json<Value>,
}

impl<Key: Send + Unpin> NamedRow<Key> {
    fn named(self) -> (Key, Named) {
        let named = Named {
            total: self.total,
            entries: self.entries,
        };
        (self.key, named)
    }
}

/// The rules with an `ERROR` or `FAIL` result per attestation that has one, errors first and then
/// in the order of the results. The results are read by attestation, which `offset 0` keeps the
/// planner from turning into a scan of all of them.
pub(crate) async fn failed_rules(
    connection: &mut PgConnection,
    attestations: &[String],
) -> Result<HashMap<String, Named>, sqlx::Error> {
    if attestations.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<NamedRow<String>> = sqlx::query_as(
        "select a.id as key, failed.total, failed.entries
         from unnest($1::text[]) as a(id)
         cross join lateral (
             select count(*) as total,
                    jsonb_agg(jsonb_build_object(
                        'source', coalesce(r.rule_source, ''), 'path', coalesce(r.rule_path, ''),
                        'id', coalesce(r.rule_local_id, r.rule_id),
                        'version', coalesce(r.rule_version, ''), 'status', r.status)
                        order by r.place) filter (where r.place <= $2) as entries
             from (
                 select *, row_number() over (order by status, position) as place
                 from attestation_results
                 where attestation_id = a.id::uuid and status in ('ERROR', 'FAIL')
                 offset 0
             ) as r
         ) as failed
         where failed.total > 0",
    )
    .bind(attestations)
    .bind(MAX_NAMED)
    .fetch_all(connection)
    .await?;
    Ok(rows.into_iter().map(NamedRow::named).collect())
}

/// The repositories and Rule Sets of failing policy reasons, one per position.
#[derive(Default)]
pub(crate) struct FailingSets {
    repositories: Vec<String>,
    sources: Vec<String>,
    paths: Vec<String>,
    ids: Vec<String>,
}

impl FailingSets {
    pub(crate) fn push(&mut self, repository: &str, source: &str, path: &str, id: &str) {
        self.repositories.push(repository.to_owned());
        self.sources.push(source.to_owned());
        self.paths.push(path.to_owned());
        self.ids.push(id.to_owned());
    }

    /// The members that do not pass of each failing Rule Set by its position. A failing outcome
    /// rests on the highest bound version: `policy_outcome.sql` takes a version at or above the
    /// minimum first and a complete one next, which a failing Rule Set does not have there.
    pub(crate) async fn members(
        &self,
        connection: &mut PgConnection,
    ) -> Result<HashMap<i64, Named>, sqlx::Error> {
        if self.repositories.is_empty() {
            return Ok(HashMap::new());
        }
        let rows: Vec<NamedRow<i64>> = sqlx::query_as(
            "select f.position as key,
                    jsonb_array_length(bound.non_passing_members)::bigint as total,
                    jsonb_path_query_array(bound.non_passing_members, '$[0 to $last]',
                                           jsonb_build_object('last', $5::integer - 1)) as entries
             from unnest($1::text[], $2::text[], $3::text[], $4::text[]) with ordinality
                  as f(repository, source, path, id, position)
             cross join lateral (
                 select c.non_passing_members
                 from repository_current_rule_set_completeness as c
                 where (c.repository, c.rule_set_source, c.rule_set_path, c.rule_set_id)
                       = (f.repository, f.source, f.path, f.id)
                 order by array[split_part(c.version, '.', 1)::numeric,
                                split_part(c.version, '.', 2)::numeric,
                                coalesce(nullif(split_part(c.version, '.', 3), '')::numeric, 0)]
                          desc
                 limit 1
             ) as bound",
        )
        .bind(&self.repositories)
        .bind(&self.sources)
        .bind(&self.paths)
        .bind(&self.ids)
        .bind(MAX_NAMED)
        .fetch_all(connection)
        .await?;
        Ok(rows.into_iter().map(NamedRow::named).collect())
    }
}
