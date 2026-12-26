//! The repositories by their own identity (why:DEC-0081), as the syncs register them.

use crate::{commit_summaries, database, platform_facts, rule_results};
use chrono::{DateTime, Utc};
use sqlx::postgres::PgConnection;
use sqlx::{AssertSqlSafe, FromRow};
use std::collections::{HashMap, HashSet};

/// The kinds of records that arrive under a name. A collector and an administrator report the others
/// only for a registered repository.
const RECEIVED_RECORDS: [&str; 8] = [
    "attestations",
    "commit_links",
    "pushes",
    "push_commits",
    "release_facts",
    "deployment_events",
    "policy_states",
    "policy_binding_events",
];

/// What the ledger keeps for an unverified repository and computes again for the one it becomes.
const DERIVED_STATE: [&str; 6] = [
    "repository_current_rule_set_completeness",
    "rule_result_days",
    "rule_result_totals",
    "commit_summaries",
    "commit_summary_runs",
    "rule_set_versions_seen",
];

/// A repository as a collector found it: its full name and the number it has at the code host.
pub(crate) struct Sighting {
    pub platform: String,
    pub host: String,
    pub name: String,
    pub platform_id: Option<i64>,
    pub seen_at: DateTime<Utc>,
}

/// The repositories of the sightings of a sync by their names. A sighting without one is late:
/// another repository has taken its name since.
#[derive(Default)]
pub(crate) struct Registration {
    pub repositories: HashMap<String, i64>,
    /// The repositories that a name led to before it was given to another one.
    pub displaced: Vec<i64>,
    /// The repositories that an unverified one was merged into, whose policies may have changed.
    pub merged: Vec<i64>,
}

#[derive(FromRow)]
struct Registered {
    id: i64,
    name: String,
    platform: Option<String>,
    platform_id: Option<i64>,
    named_at: Option<DateTime<Utc>>,
}

impl Registered {
    fn is_verified(&self) -> bool {
        self.platform.is_some()
    }

    fn was_named_after(&self, sighting: &Sighting) -> bool {
        self.named_at.is_some_and(|time| time > sighting.seen_at)
    }

    /// Whether a sighting under a name that leads to this repository can be this repository.
    fn matches(&self, sighting: &Sighting) -> bool {
        if sighting.platform_id.is_some() {
            self.platform_id.is_none()
        } else {
            !self.is_verified() || self.name == sighting.name
        }
    }
}

/// The repository that a name leads to, created when the name is unknown. Until the transaction
/// ends, the name leads to no other one.
pub(crate) async fn identify(
    connection: &mut PgConnection,
    name: &str,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("select identify_repository($1)")
        .bind(name)
        .fetch_one(connection)
        .await
}

/// Registers the repositories that a sync found, in the order of their names.
pub(crate) async fn register(
    connection: &mut PgConnection,
    mut sightings: Vec<Sighting>,
) -> Result<Registration, sqlx::Error> {
    sightings.sort_by(|one, other| one.name.cmp(&other.name));
    let names: Vec<&str> = sightings.iter().map(|seen| seen.name.as_str()).collect();
    let known: Vec<Registered> = sqlx::query_as(
        "select r.id, r.name, r.platform, r.platform_id, r.named_at
         from repository_names as n join repositories as r on r.id = n.repository_id
         where n.name = any($1) and r.name = n.name and r.platform is not null",
    )
    .bind(&names)
    .fetch_all(&mut *connection)
    .await?;
    let known: HashMap<String, Registered> = known
        .into_iter()
        .map(|repository| (repository.name.clone(), repository))
        .collect();

    let mut registration = Registration::default();
    let mut found = HashSet::new();
    for seen in sightings {
        let unchanged = known.get(&seen.name).filter(|repository| {
            seen.platform_id.is_none() || seen.platform_id == repository.platform_id
        });
        let repository = match unchanged {
            Some(repository) => Some(repository.id),
            None => register_one(connection, &seen, &mut registration).await?,
        };
        if let Some(repository) = repository
            && found.insert(repository)
        {
            registration.repositories.insert(seen.name, repository);
        }
    }
    Ok(registration)
}

async fn register_one(
    connection: &mut PgConnection,
    seen: &Sighting,
    registration: &mut Registration,
) -> Result<Option<i64>, sqlx::Error> {
    lock_name(connection, &seen.name).await?;
    let holder: Option<Registered> = sqlx::query_as(
        "select r.id, r.name, r.platform, r.platform_id, r.named_at
         from repository_names as n join repositories as r on r.id = n.repository_id
         where n.name = $1 for no key update",
    )
    .bind(&seen.name)
    .fetch_optional(&mut *connection)
    .await?;
    let numbered: Option<Registered> = sqlx::query_as(
        "select id, name, platform, platform_id, named_at from repositories
         where platform = $1 and host = $2 and platform_id = $3 for no key update",
    )
    .bind(&seen.platform)
    .bind(&seen.host)
    .bind(seen.platform_id)
    .fetch_optional(&mut *connection)
    .await?;
    let holder_is_newer = holder
        .as_ref()
        .is_some_and(|holder| holder.was_named_after(seen));

    let repository = match (numbered, &holder) {
        (Some(known), Some(holder)) if known.id != holder.id && !holder.is_verified() => {
            merge(connection, holder, &known).await?;
            rename(connection, &known, seen).await?;
            registration.merged.push(known.id);
            return Ok(Some(known.id));
        }
        (Some(known), _) => {
            rename(connection, &known, seen).await?;
            known.id
        }
        (None, Some(holder)) if holder.matches(seen) => {
            complete(connection, holder, seen).await?;
            return Ok(Some(holder.id));
        }
        (None, Some(_)) if holder_is_newer => return Ok(None),
        (None, _) => create(connection, seen).await?,
    };
    if !holder_is_newer {
        lead_name_to(connection, &seen.name, repository).await?;
        registration.displaced.extend(
            holder
                .map(|holder| holder.id)
                .filter(|holder| *holder != repository),
        );
    }
    Ok(Some(repository))
}

/// Makes the records that arrive under the name wait until it is known where it leads.
async fn lock_name(connection: &mut PgConnection, name: &str) -> Result<(), sqlx::Error> {
    sqlx::query("select pg_advisory_xact_lock(hashtextextended('repository-name/' || $1, 0))")
        .bind(name)
        .execute(connection)
        .await
        .map(drop)
}

async fn create(connection: &mut PgConnection, seen: &Sighting) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "insert into repositories (name, platform, host, platform_id, named_at)
         values ($1, $2, $3, $4, $5) returning id",
    )
    .bind(&seen.name)
    .bind(&seen.platform)
    .bind(&seen.host)
    .bind(seen.platform_id)
    .bind(seen.seen_at)
    .fetch_one(connection)
    .await
}

/// Verifies a repository that so far was known by its name alone, or adds its number.
async fn complete(
    connection: &mut PgConnection,
    repository: &Registered,
    seen: &Sighting,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "update repositories
         set platform = $2, host = $3, platform_id = coalesce(platform_id, $4),
             named_at = coalesce(named_at, $5)
         where id = $1",
    )
    .bind(repository.id)
    .bind(&seen.platform)
    .bind(&seen.host)
    .bind(seen.platform_id)
    .bind(seen.seen_at)
    .execute(connection)
    .await
    .map(drop)
}

async fn rename(
    connection: &mut PgConnection,
    repository: &Registered,
    seen: &Sighting,
) -> Result<(), sqlx::Error> {
    if repository.name == seen.name || repository.was_named_after(seen) {
        return Ok(());
    }
    sqlx::query("update repositories set name = $2, named_at = $3 where id = $1")
        .bind(repository.id)
        .bind(&seen.name)
        .bind(seen.seen_at)
        .execute(connection)
        .await
        .map(drop)
}

async fn lead_name_to(
    connection: &mut PgConnection,
    name: &str,
    repository: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "insert into repository_names (name, repository_id) values ($1, $2)
         on conflict (name) do update set repository_id = excluded.repository_id",
    )
    .bind(name)
    .bind(repository)
    .execute(connection)
    .await
    .map(drop)
}

/// Waits for the backfills and registrations that write for one of the repositories, and makes later
/// ones wait. They take locks of one kind in the order of the identities, too.
async fn lock_kept_state(
    connection: &mut PgConnection,
    repositories: &[i64],
) -> Result<(), sqlx::Error> {
    for kind in ["rule-results", "commit-summaries", "completeness"] {
        sqlx::query(
            "select pg_advisory_xact_lock(hashtextextended($1 || '/' || id, 0))
             from (select id from unnest($2::bigint[]) as id order by id) as locked",
        )
        .bind(kind)
        .bind(repositories)
        .execute(&mut *connection)
        .await?;
    }
    Ok(())
}

/// Keeps each policy bound to an owner that is bound for one of two repositories about to become one,
/// also when its binding to the other one ended later: whoever noticed a new name bound the policy
/// under it and unbound it under the former one.
async fn keep_bound(
    connection: &mut PgConnection,
    unverified: i64,
    known: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "with latest as (
             select distinct on (platform, host, owner, path, ref, repository_id) *
             from policy_binding_events
             where repository_id in ($1, $2)
             order by platform, host, owner, path, ref, repository_id, id desc
         )
         insert into policy_binding_events
             (platform, host, owner, source, path, ref, event, actor_id, actor_name, occurred_at,
              repository_id)
         select b.platform, b.host, b.owner, b.source, b.path, b.ref, 'bound', b.actor_id,
                b.actor_name, e.occurred_at, $2
         from latest as b
         join latest as e using (platform, host, owner, path, ref)
         where b.event = 'bound' and e.event = 'unbound' and e.id > b.id
         order by e.id",
    )
    .bind(unverified)
    .bind(known)
    .execute(connection)
    .await
    .map(drop)
}

/// Gives the records of an unverified repository, which has one name, to the registered one it
/// turned out to be, and computes again what the ledger keeps for that one. Nothing else refers to
/// an unverified repository. The kept policy state follows with the sync.
async fn merge(
    connection: &mut PgConnection,
    unverified: &Registered,
    known: &Registered,
) -> Result<(), sqlx::Error> {
    // No record of the known repository arrives meanwhile, as none arrives of the unverified one.
    sqlx::query(
        "select from repository_names where repository_id = $1 order by name for no key update",
    )
    .bind(known.id)
    .execute(&mut *connection)
    .await?;
    lock_kept_state(connection, &[unverified.id, known.id]).await?;
    database::forget_current_records(connection, &[unverified.id, known.id]).await?;
    for table in DERIVED_STATE {
        sqlx::query(AssertSqlSafe(format!(
            "delete from {table} where repository_id = $1"
        )))
        .bind(unverified.id)
        .execute(&mut *connection)
        .await?;
    }
    // A repository records a release version once, by the report received first.
    sqlx::query(
        "delete from release_facts as repeated using release_facts as first
         where repeated.repository_id in ($1, $2) and first.repository_id in ($1, $2)
           and first.version = repeated.version
           and (first.received_at, first.repository_id)
               < (repeated.received_at, repeated.repository_id)",
    )
    .bind(unverified.id)
    .bind(known.id)
    .execute(&mut *connection)
    .await?;
    keep_bound(connection, unverified.id, known.id).await?;
    for table in RECEIVED_RECORDS {
        sqlx::query(AssertSqlSafe(format!(
            "update {table} set repository_id = $2 where repository_id = $1"
        )))
        .bind(unverified.id)
        .bind(known.id)
        .execute(&mut *connection)
        .await?;
    }
    lead_name_to(connection, &unverified.name, known.id).await?;
    sqlx::query("delete from repositories where id = $1")
        .bind(unverified.id)
        .execute(&mut *connection)
        .await?;

    database::keep_current_records(connection, known.id).await?;
    rule_results::recount(connection, known.id).await?;
    commit_summaries::backfill(connection, &[known.id]).await?;
    platform_facts::keep_evidence(connection, known.id).await?;
    database::recompute_rule_set_completeness(connection, &[known.id]).await
}
