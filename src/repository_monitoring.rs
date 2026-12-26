use crate::contract::{Contract, is_valid, parse_schema, validator};
use crate::repository_identity::RepositoryIdentity;
use crate::viewer_access::Visibility;
use anyhow::{Result, ensure};
use chrono::TimeDelta;
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgConnection, PgPool};
use std::sync::LazyLock;

static VALIDATOR: Contract = LazyLock::new(|| {
    let schema = parse_schema(include_str!(
        "../why/contracts/ingest/repository-monitoring.schema.json"
    ))?;
    validator(&schema)
});

#[derive(Clone, Copy)]
pub(crate) enum MonitoringAction {
    Set,
    Clear,
}

pub(crate) enum MonitoringOutcome {
    Stored,
    UnknownRepository,
    NotAdministrator,
}

#[derive(Deserialize)]
pub(crate) struct MonitoringRequest {
    #[serde(rename = "sender")]
    _sender: String,
    #[serde(deserialize_with = "RepositoryIdentity::deserialize_ingest")]
    repository: RepositoryIdentity,
    actor: String,
    actor_name: String,
    mode: Option<String>,
    note: Option<String>,
}

impl MonitoringRequest {
    pub(crate) fn parse(body: &[u8], action: MonitoringAction) -> Result<Self> {
        let request: Self = serde_json::from_slice(body)?;
        let value = serde_json::from_slice(body)?;
        ensure!(is_valid(&VALIDATOR, &value)?, "invalid monitoring request");
        ensure!(
            request.actor.parse::<i64>().is_ok(),
            "the actor is not a platform user ID"
        );
        ensure!(
            request.mode.is_some() == matches!(action, MonitoringAction::Set),
            "monitoring fields do not match the endpoint"
        );
        Ok(request)
    }

    pub(crate) async fn store(
        self,
        pool: &PgPool,
        max_age: TimeDelta,
    ) -> Result<MonitoringOutcome, sqlx::Error> {
        let known: bool = sqlx::query_scalar(
            "select exists (select 1 from repository_inventory where repository = $1)
                 or exists (select 1 from attestations where repository = $1)",
        )
        .bind(&self.repository)
        .fetch_one(pool)
        .await?;
        if !known {
            return Ok(MonitoringOutcome::UnknownRepository);
        }
        if !self.actor_administers(pool, max_age).await? {
            return Ok(MonitoringOutcome::NotAdministrator);
        }

        if let Some((mode, note)) = self.mode.zip(self.note) {
            sqlx::query(
                "with changed as (
                     insert into repository_monitoring as current
                         (repository, mode, note, set_by, set_by_name, set_at)
                     values ($1, $2, $3, $4, $5, clock_timestamp())
                     on conflict (repository) do update
                     set mode = excluded.mode, note = excluded.note, set_by = excluded.set_by,
                         set_by_name = excluded.set_by_name, set_at = clock_timestamp()
                     where (current.mode, current.note, current.set_by, current.set_by_name)
                        is distinct from (excluded.mode, excluded.note, excluded.set_by, excluded.set_by_name)
                     returning repository, mode, note, set_by, set_by_name, set_at
                 )
                 insert into repository_monitoring_events
                     (repository, event, mode, note, actor_id, actor_name, occurred_at)
                 select repository, 'set', mode, note, set_by, set_by_name, set_at from changed",
            )
            .bind(self.repository)
            .bind(mode)
            .bind(note)
            .bind(self.actor)
            .bind(self.actor_name)
            .execute(pool)
            .await?;
        } else {
            sqlx::query(
                "with removed as (
                     delete from repository_monitoring where repository = $1 returning repository
                 )
                 insert into repository_monitoring_events
                     (repository, event, actor_id, actor_name, occurred_at)
                 select repository, 'clear', $2, $3, clock_timestamp() from removed",
            )
            .bind(self.repository)
            .bind(self.actor)
            .bind(self.actor_name)
            .execute(pool)
            .await?;
        }
        Ok(MonitoringOutcome::Stored)
    }

    async fn actor_administers(
        &self,
        pool: &PgPool,
        max_age: TimeDelta,
    ) -> Result<bool, sqlx::Error> {
        let Ok(actor) = self.actor.parse::<i64>() else {
            return Ok(false);
        };
        sqlx::query_scalar(
            "select exists (
                 select 1
                 from repository_inventory as inventory
                 join repository_access as access using (platform, host, owner, name)
                 join repository_access_users as person using (platform, host, owner, name)
                 where inventory.repository = $1
                   and inventory.gone_at is null
                   and person.user_id = $2
                   and person.administrator
                   and access.read_at >= now() - make_interval(secs => $3)
             )",
        )
        .bind(&self.repository)
        .bind(actor)
        .bind(max_age.as_seconds_f64())
        .fetch_one(pool)
        .await
    }
}

/// Moves the settings of former names to the present repositories that carry their number, where
/// either belongs to `owner`. The former name loses its setting even when the present repository
/// has one, so that a later sync cannot bring it back.
pub(crate) async fn move_to_present_names(
    connection: &mut PgConnection,
    platform: &str,
    host: &str,
    owner: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "with removed as (
             delete from repository_monitoring as setting
             using repository_inventory as former
             join repository_inventory as present using (platform, host, platform_id)
             where setting.repository = former.repository
               and former.gone_at is not null and present.gone_at is null
               and platform = $1 and host = $2 and $3 in (former.owner, present.owner)
             returning setting.*, present.repository as present_repository
         ), cleared as (
             insert into repository_monitoring_events
                 (repository, event, actor_id, actor_name, occurred_at)
             select repository, 'clear', set_by, set_by_name, clock_timestamp() from removed
         ), moved as (
             insert into repository_monitoring (repository, mode, note, set_by, set_by_name, set_at)
             select present_repository, mode, note, set_by, set_by_name, set_at from removed
             on conflict (repository) do nothing
             returning repository, mode, note, set_by, set_by_name
         )
         insert into repository_monitoring_events
             (repository, event, mode, note, actor_id, actor_name, occurred_at)
         select repository, 'set', mode, note, set_by, set_by_name, clock_timestamp() from moved",
    )
    .bind(platform)
    .bind(host)
    .bind(owner)
    .execute(connection)
    .await
    .map(drop)
}

#[derive(Serialize, FromRow)]
pub struct MonitoringEvent {
    id: String,
    event: String,
    mode: Option<String>,
    note: Option<String>,
    actor: String,
    actor_name: String,
    occurred_at: String,
}

/// One page of the monitoring history of a repository, newest first. A repository the viewer
/// cannot see has no history. `None` means that the cursor names no event in scope.
pub(crate) async fn history_page(
    pool: &PgPool,
    repository: &str,
    before: Option<i64>,
    limit: i64,
    visible: Visibility,
) -> Result<Option<Vec<MonitoringEvent>>, sqlx::Error> {
    if !visible.includes(pool, repository).await? {
        return Ok(before.is_none().then(Vec::new));
    }
    if let Some(id) = before {
        let in_scope: bool = sqlx::query_scalar(
            "select exists (select from repository_monitoring_events
                            where id = $1 and repository = $2)",
        )
        .bind(id)
        .bind(repository)
        .fetch_one(pool)
        .await?;
        if !in_scope {
            return Ok(None);
        }
    }
    sqlx::query_as(
        r#"select id::text as id, event, mode, note, actor_id as actor, actor_name,
                  to_char(occurred_at at time zone 'utc', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') as occurred_at
           from repository_monitoring_events
           where repository = $1
             and ($2::bigint is null or (occurred_at, id) < (
                 select occurred_at, id from repository_monitoring_events where id = $2))
           order by occurred_at desc, id desc
           limit $3"#,
    )
    .bind(repository)
    .bind(before)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map(Some)
}
