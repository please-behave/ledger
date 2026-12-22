use crate::contract::{Contract, is_valid};
use crate::policy_registration::{PolicySource, policy_contract};
use crate::registration::parse_unique_integer_json;
use crate::repository_identity::RepositoryIdentity;
use anyhow::{Result, ensure};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use sqlx::postgres::PgConnection;
use sqlx::types::Json;
use sqlx::{FromRow, PgPool};
use std::sync::LazyLock;

const SCHEMA: &str = "policy-bindings.schema.json";
static WRITE_VALIDATOR: Contract = LazyLock::new(|| policy_contract(SCHEMA));
static OWNER_VALIDATOR: Contract =
    LazyLock::new(|| policy_contract("policy-bindings.schema.json#/$defs/owner"));

#[derive(Deserialize, Serialize)]
pub(crate) struct Owner {
    pub platform: String,
    pub host: RepositoryIdentity,
    #[serde(rename = "owner")]
    pub name: RepositoryIdentity,
}

impl Owner {
    pub fn is_valid(&self) -> Result<bool> {
        is_valid(&OWNER_VALIDATOR, &serde_json::to_value(self)?)
    }

    async fn visible_to(
        &self,
        connection: &mut PgConnection,
        viewer: i64,
        max_age: TimeDelta,
    ) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar(
            "select exists (
                 select 1
                 from repository_access_users as person
                 join repository_access as access using (platform, host, owner, name)
                 join repository_inventory as inventory using (platform, host, owner, name)
                 where (person.platform, person.host, person.owner) = ($1, $2, $3)
                   and person.user_id = $4
                   and inventory.gone_at is null
                   and access.read_at >= now() - make_interval(secs => $5)
             )",
        )
        .bind(&self.platform)
        .bind(&self.host)
        .bind(&self.name)
        .bind(viewer)
        .bind(max_age.as_seconds_f64())
        .fetch_one(connection)
        .await
    }

    async fn administered_by(
        &self,
        connection: &mut PgConnection,
        viewer: i64,
        max_age: TimeDelta,
    ) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar(
            "select exists (
                 select 1
                 from owner_administrators as administrators
                 join owner_administrator_users as person using (platform, host, owner)
                 where (administrators.platform, administrators.host, administrators.owner)
                     = ($1, $2, $3)
                   and administrators.coverage = 'known'
                   and person.user_id = $4
                   and administrators.read_at >= statement_timestamp() - make_interval(secs => $5)
             )",
        )
        .bind(&self.platform)
        .bind(&self.host)
        .bind(&self.name)
        .bind(viewer)
        .bind(max_age.as_seconds_f64())
        .fetch_one(connection)
        .await
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    Bind,
    Unbind,
}

impl Action {
    fn event(self) -> &'static str {
        match self {
            Self::Bind => "bound",
            Self::Unbind => "unbound",
        }
    }
}

pub(crate) enum Outcome {
    Accepted,
    NotAdministrator,
    LimitReached,
}

#[derive(Deserialize)]
pub(crate) struct BindingRequest {
    owner: Owner,
    policy: PolicySource,
    #[serde(deserialize_with = "actor_id")]
    actor: i64,
    actor_name: String,
}

fn actor_id<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
    String::deserialize(deserializer)?
        .parse()
        .map_err(serde::de::Error::custom)
}

impl BindingRequest {
    pub fn parse(body: &[u8]) -> Result<Self> {
        let value = parse_unique_integer_json(body)?;
        ensure!(
            is_valid(&WRITE_VALIDATOR, &value)?,
            "invalid binding request"
        );
        let request: Self = serde_json::from_value(value)?;
        ensure!(request.policy.valid_identity(), "invalid policy source");
        Ok(request)
    }

    pub async fn store(
        &self,
        pool: &PgPool,
        action: Action,
        max_age: TimeDelta,
        max_bindings: usize,
        config: &crate::config::OverviewConfig,
    ) -> Result<Outcome, sqlx::Error> {
        let mut transaction = pool.begin().await?;
        let owner = &self.owner;
        // The snapshot row serializes this owner's writes with each other and with syncs
        // that replace the administrator list. Check the actor after acquiring it.
        let locked = sqlx::query_scalar::<_, bool>(
            "select true from owner_administrators
             where (platform, host, owner) = ($1, $2, $3) for update",
        )
        .bind(&owner.platform)
        .bind(&owner.host)
        .bind(&owner.name)
        .fetch_optional(&mut *transaction)
        .await?;
        if locked.is_none()
            || !owner
                .administered_by(&mut transaction, self.actor, max_age)
                .await?
        {
            return Ok(Outcome::NotAdministrator);
        }

        let (count, bound): (i64, bool) = sqlx::query_as(
            "select count(*), coalesce(bool_or((source, path, ref) = ($4, $5, $6)), false)
             from (
                 select distinct on (source, path, ref) source, path, ref, event
                 from policy_binding_events where (platform, host, owner) = ($1, $2, $3)
                 order by source, path, ref, id desc
             ) as latest
             where event = 'bound'",
        )
        .bind(&owner.platform)
        .bind(&owner.host)
        .bind(&owner.name)
        .bind(&self.policy.source)
        .bind(&self.policy.path)
        .bind(&self.policy.branch_ref)
        .fetch_one(&mut *transaction)
        .await?;
        let bind = action == Action::Bind;
        if bind == bound {
            return Ok(Outcome::Accepted);
        }
        if bind && count.cast_unsigned() >= max_bindings as u64 {
            return Ok(Outcome::LimitReached);
        }

        sqlx::query(
            "insert into policy_binding_events
                 (platform, host, owner, source, path, ref, event, actor_id, actor_name)
             values ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(&owner.platform)
        .bind(&owner.host)
        .bind(&owner.name)
        .bind(&self.policy.source)
        .bind(&self.policy.path)
        .bind(&self.policy.branch_ref)
        .bind(action.event())
        .bind(self.actor)
        .bind(&self.actor_name)
        .execute(&mut *transaction)
        .await?;
        crate::policy_requirements::keep(
            &mut transaction,
            &crate::policy_requirements::Selection::Owner {
                platform: &owner.platform,
                host: &owner.host,
                owner: &owner.name,
            },
            config,
        )
        .await?;
        transaction.commit().await?;
        Ok(Outcome::Accepted)
    }
}

#[derive(FromRow, Serialize)]
struct BindingDetails {
    policy: Json<PolicySource>,
    actor: String,
    actor_name: String,
    occurred_at: DateTime<Utc>,
}

#[derive(Deserialize, Serialize)]
struct Registration {
    #[serde(rename = "registration")]
    id: String,
    version: Option<String>,
    commit: String,
    registered_at: DateTime<Utc>,
}

#[derive(FromRow, Serialize)]
struct Binding {
    #[sqlx(flatten)]
    #[serde(flatten)]
    details: BindingDetails,
    registration: Option<Json<Registration>>,
}

#[derive(FromRow, Serialize)]
struct BindingEvent {
    #[sqlx(flatten)]
    #[serde(flatten)]
    details: BindingDetails,
    id: String,
    event: String,
}

#[derive(Default, Serialize)]
pub(crate) struct PolicyBindings {
    bindings: Vec<Binding>,
    history: Vec<BindingEvent>,
    next_before: Option<String>,
    viewer_administers_owner: bool,
}

pub(crate) async fn read(
    pool: &PgPool,
    owner: &Owner,
    viewer: i64,
    max_age: TimeDelta,
    limit: i64,
    before: Option<i64>,
) -> Result<PolicyBindings, sqlx::Error> {
    let mut transaction = pool.begin().await?;
    // Keep visibility, the active bindings and the history on the same snapshot.
    sqlx::query("set transaction isolation level repeatable read, read only")
        .execute(&mut *transaction)
        .await?;
    if !owner.visible_to(&mut transaction, viewer, max_age).await? {
        return Ok(PolicyBindings::default());
    }
    let viewer_administers_owner = owner
        .administered_by(&mut transaction, viewer, max_age)
        .await?;
    let bindings = sqlx::query_as(
        "select jsonb_build_object('source', latest.source, 'path', latest.path, 'ref', latest.ref) as policy,
                latest.actor_id::text as actor, latest.actor_name, latest.occurred_at,
                to_jsonb(state) as registration
         from (
             select distinct on (source, path, ref)
                    source, path, ref, event, actor_id, actor_name, occurred_at
             from policy_binding_events where (platform, host, owner) = ($1, $2, $3)
             order by source, path, ref, id desc
         ) as latest
         left join lateral (
             select id::text as registration, version, commit_sha as commit, registered_at
             from policy_states
             where (source, path, ref) = (latest.source, latest.path, latest.ref)
               and became_current
             order by registered_at desc, id desc
             limit 1
         ) as state on true
         where latest.event = 'bound'
         order by latest.source, latest.path, latest.ref",
    )
    .bind(&owner.platform)
    .bind(&owner.host)
    .bind(&owner.name)
    .fetch_all(&mut *transaction)
    .await?;
    let mut history: Vec<BindingEvent> = sqlx::query_as(
        "select jsonb_build_object('source', source, 'path', path, 'ref', ref) as policy,
                actor_id::text as actor, actor_name, occurred_at, id::text as id, event
         from policy_binding_events as events
         where (platform, host, owner) = ($1, $2, $3)
           and ($4::bigint is null or (occurred_at, events.id) < (
               select occurred_at, id from policy_binding_events
               where id = $4 and (platform, host, owner) = ($1, $2, $3)
           ))
         order by occurred_at desc, events.id desc
         limit $5",
    )
    .bind(&owner.platform)
    .bind(&owner.host)
    .bind(&owner.name)
    .bind(before)
    .bind(limit + 1)
    .fetch_all(&mut *transaction)
    .await?;
    transaction.commit().await?;
    let next_before = if history.len() as u64 > limit.cast_unsigned() {
        history.pop();
        history.last().map(|event| event.id.clone())
    } else {
        None
    };
    Ok(PolicyBindings {
        bindings,
        history,
        next_before,
        viewer_administers_owner,
    })
}
