use crate::contract::{Contract, is_valid, parse_schema, validator};
use anyhow::{Result, ensure};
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

#[derive(Deserialize)]
pub(crate) struct MonitoringRequest {
    #[serde(rename = "sender")]
    _sender: String,
    repository: String,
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
            request.mode.is_some() == matches!(action, MonitoringAction::Set),
            "monitoring fields do not match the endpoint"
        );
        Ok(request)
    }

    pub(crate) async fn store(self, pool: &PgPool) -> Result<bool, sqlx::Error> {
        let known: bool = sqlx::query_scalar(
            "select exists (select 1 from repository_inventory where repository = $1)
                 or exists (select 1 from attestations where repository = $1)",
        )
        .bind(&self.repository)
        .fetch_one(pool)
        .await?;
        if !known {
            return Ok(false);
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
        Ok(true)
    }
}
