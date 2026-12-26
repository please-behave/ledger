use crate::contract::{Contract, is_valid};
use crate::policy_registration::{PolicySource, policy_contract};
use crate::registration::parse_unique_integer_json;
use crate::repository_identity::RepositoryIdentity;
use crate::repository_registry;
use crate::viewer_access::visible_repositories_sql;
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
                 join repository_access as access using (repository_id)
                 join repository_inventory as inventory using (repository_id)
                 where (inventory.platform, inventory.host, inventory.owner) = ($1, $2, $3)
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
        // Before the lock of the owner, in the order of a sync. A repository created for an unknown
        // name lasts only when the binding is stored.
        let named = repository_registry::identify(&mut transaction, &self.policy.source).await?;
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

        let active = self.active(&mut transaction, max_age).await?;
        let bound = match action {
            Action::Bind => active
                .iter()
                .find(|binding| binding.same_branch && binding.repository_id == named),
            Action::Unbind => Self::binding_to_end(&active, named),
        };
        let (repository, source) = match (action, bound) {
            (Action::Bind, None) if active.len() >= max_bindings => {
                return Ok(Outcome::LimitReached);
            }
            (Action::Bind, None) => (named, &*self.policy.source),
            // The event that ends a binding carries the name it was bound under, so that no reader
            // of the history learns another one.
            (Action::Unbind, Some(bound)) => (bound.repository_id, &*bound.bound_as),
            _ => return Ok(Outcome::Accepted),
        };

        sqlx::query(
            "insert into policy_binding_events
                 (platform, host, owner, source, path, ref, event, actor_id, actor_name,
                  repository_id)
             values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
        )
        .bind(&owner.platform)
        .bind(&owner.host)
        .bind(&owner.name)
        .bind(source)
        .bind(&self.policy.path)
        .bind(&self.policy.branch_ref)
        .bind(action.event())
        .bind(self.actor)
        .bind(&self.actor_name)
        .bind(repository)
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

    /// The active bindings of the owner, those of the repository registered last first.
    async fn active(
        &self,
        connection: &mut PgConnection,
        max_age: TimeDelta,
    ) -> Result<Vec<ActiveBinding>, sqlx::Error> {
        sqlx::query_as(concat!(
            "with visible as (",
            visible_repositories_sql!("$4", "$5"),
            ")
             select repository_id, source as bound_as, (path, ref) = ($7, $8) as same_branch,
                    policy_source_named($6, repository_id, source, visible) as named,
                    policy_source_shown(repository_id, source, visible) = $6 as shown
             from (
                 select distinct on (repository_id, path, ref) repository_id, source, path, ref,
                        event, repository_id in (select repository_id from visible) as visible
                 from policy_binding_events where (platform, host, owner) = ($1, $2, $3)
                 order by repository_id, path, ref, id desc
             ) as latest
             where event = 'bound'
             order by repository_id desc"
        ))
        .bind(&self.owner.platform)
        .bind(&self.owner.host)
        .bind(&self.owner.name)
        .bind(self.actor)
        .bind(max_age.as_seconds_f64())
        .bind(&self.policy.source)
        .bind(&self.policy.path)
        .bind(&self.policy.branch_ref)
        .fetch_all(connection)
        .await
    }

    /// The binding that the request ends: that of the repository its name leads to, or else of an
    /// earlier one that the actor still reads under that name. An actor who cannot see the
    /// repository ends its binding only under the name it was bound under.
    fn binding_to_end(active: &[ActiveBinding], named: i64) -> Option<&ActiveBinding> {
        let found = || active.iter().filter(|binding| binding.same_branch);
        found()
            .find(|binding| binding.named && binding.repository_id == named)
            .or_else(|| found().find(|binding| binding.named || binding.shown))
    }
}

#[derive(FromRow)]
struct ActiveBinding {
    repository_id: i64,
    bound_as: String,
    same_branch: bool,
    named: bool,
    shown: bool,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    deleted_at: Option<DateTime<Utc>>,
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
    let bindings = sqlx::query_as(concat!(
        "with visible as (",
        visible_repositories_sql!("$4", "$5"),
        ")
         select jsonb_build_object('source', shown.source, 'path', latest.path,
                                   'ref', latest.ref) as policy,
                latest.actor_id::text as actor, latest.actor_name, latest.occurred_at,
                to_jsonb(state) as registration, inventory.gone_at as deleted_at
         from (
             select distinct on (repository_id, path, ref)
                    repository_id, source, path, ref, event, actor_id, actor_name, occurred_at
             from policy_binding_events where (platform, host, owner) = ($1, $2, $3)
             order by repository_id, path, ref, id desc
         ) as latest
         left join lateral (
             select id::text as registration, version, commit_sha as commit, registered_at
             from policy_states
             where (repository_id, path, ref) = (latest.repository_id, latest.path, latest.ref)
               and became_current
             order by registered_at desc, id desc
             limit 1
         ) as state on true
         left join repository_inventory as inventory
           on inventory.repository_id = latest.repository_id
          and inventory.repository_id in (select repository_id from visible)
         cross join lateral (
             select policy_source_shown(
                 latest.repository_id, latest.source,
                 latest.repository_id in (select repository_id from visible)) as source
         ) as shown
         where latest.event = 'bound'
         order by shown.source, latest.path, latest.ref,
                  latest.repository_id"
    ))
    .bind(&owner.platform)
    .bind(&owner.host)
    .bind(&owner.name)
    .bind(viewer)
    .bind(max_age.as_seconds_f64())
    .fetch_all(&mut *transaction)
    .await?;
    let mut history: Vec<BindingEvent> = sqlx::query_as(concat!(
        "with visible as (",
        visible_repositories_sql!("$6", "$7"),
        ")
         select jsonb_build_object('source', policy_source_shown(
                                       repository_id, source,
                                       repository_id in (select repository_id from visible)),
                                   'path', path, 'ref', ref) as policy,
                actor_id::text as actor, actor_name, occurred_at, id::text as id, event
         from policy_binding_events as events
         where (platform, host, owner) = ($1, $2, $3)
           and ($4::bigint is null or (occurred_at, events.id) < (
               select occurred_at, id from policy_binding_events
               where id = $4 and (platform, host, owner) = ($1, $2, $3)
           ))
         order by occurred_at desc, events.id desc
         limit $5"
    ))
    .bind(&owner.platform)
    .bind(&owner.host)
    .bind(&owner.name)
    .bind(before)
    .bind(limit + 1)
    .bind(viewer)
    .bind(max_age.as_seconds_f64())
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
