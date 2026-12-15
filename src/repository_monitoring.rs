use crate::contract::{Contract, is_valid, parse_schema, validator};
use crate::repository_identity::RepositoryIdentity;
use anyhow::{Result, ensure};
use chrono::TimeDelta;
use serde::Deserialize;
use sqlx::PgPool;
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
                "insert into repository_monitoring as current
                     (repository, mode, note, set_by, set_by_name, set_at)
                 values ($1, $2, $3, $4, $5, clock_timestamp())
                 on conflict (repository) do update
                 set mode = excluded.mode, note = excluded.note, set_by = excluded.set_by,
                     set_by_name = excluded.set_by_name, set_at = clock_timestamp()
                 where (current.mode, current.note, current.set_by, current.set_by_name)
                    is distinct from (excluded.mode, excluded.note, excluded.set_by, excluded.set_by_name)",
            )
            .bind(self.repository)
            .bind(mode)
            .bind(note)
            .bind(self.actor)
            .bind(self.actor_name)
            .execute(pool)
            .await?;
        } else {
            sqlx::query("delete from repository_monitoring where repository = $1")
                .bind(self.repository)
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
