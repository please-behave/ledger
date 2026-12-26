use crate::config::OverviewConfig;
use crate::contract::{Contract, is_valid, parse_schema};
use crate::policy_requirements;
use crate::repository_identity::RepositoryIdentity;
use crate::repository_registry::{self, Registration, Sighting};
use anyhow::{Context, Result, anyhow, ensure};
use chrono::{DateTime, Utc};
use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use sqlx::PgPool;
use sqlx::postgres::PgConnection;
use sqlx::types::Json;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::sync::LazyLock;
use uuid::Uuid;

// An older head observation never replaces a newer one of the same repository.
macro_rules! keep_newest_head {
    ($source:expr) => {
        concat!(
            "insert into repository_current_heads as current
                 (repository_id, branch, commit_sha, committed_at, observed_at)
             select distinct on (repository_id)
                    repository_id, branch, commit_sha, committed_at, observed_at ",
            $source,
            " order by repository_id, observed_at desc, branch desc, commit_sha desc
             on conflict (repository_id) do update set
                 branch = excluded.branch, commit_sha = excluded.commit_sha,
                 committed_at = excluded.committed_at, observed_at = excluded.observed_at
             where (excluded.observed_at, excluded.branch, excluded.commit_sha) >
                   (current.observed_at, current.branch, current.commit_sha)"
        )
    };
}

// An older evidenced head never replaces a newer one of the same repository. A head is evidenced
// when a check attestation names its commit in the same repository.
macro_rules! keep_newest_evidenced_head {
    ($source:expr) => {
        concat!(
            "insert into repository_current_evidenced_heads as current
                 (repository_id, branch, commit_sha, observed_at)
             select distinct on (repository_id) repository_id, branch, commit_sha, observed_at ",
            $source,
            " order by repository_id, observed_at desc, branch desc, commit_sha desc
             on conflict (repository_id) do update set
                 branch = excluded.branch, commit_sha = excluded.commit_sha,
                 observed_at = excluded.observed_at
             where (excluded.observed_at, excluded.branch, excluded.commit_sha) >
                   (current.observed_at, current.branch, current.commit_sha)"
        )
    };
}

// The observation gap of a repository is its head observations after its evidenced head, or all of
// them without one. It is recomputed from the history of the repository, so that it answers exactly
// as a search of the history, whichever fact arrived first. The source gives each repository with
// its evidenced head as `observed_at`, `branch` and `commit_sha`, null without one.
macro_rules! keep_observation_gap {
    ($repositories:expr) => {
        concat!(
            "insert into repository_current_observation_gaps
                 (repository_id, first_uncovered_at, observed_heads_since_evidence)
             select r.repository_id, gap.first_uncovered_at, gap.observed_heads_since_evidence
             from (",
            $repositories,
            ") as r
             cross join lateral (
                 select min(observed.observed_at) as first_uncovered_at,
                        count(*) as observed_heads_since_evidence
                 from repository_head_observations as observed
                 where observed.repository_id = r.repository_id
                   and (r.observed_at is null or
                        (observed.observed_at, observed.branch, observed.commit_sha) >
                        (r.observed_at, r.branch, r.commit_sha))
             ) as gap
             on conflict (repository_id) do update set
                 first_uncovered_at = excluded.first_uncovered_at,
                 observed_heads_since_evidence = excluded.observed_heads_since_evidence"
        )
    };
}

static VALIDATOR: Contract = LazyLock::new(|| {
    let schema = parse_schema(include_str!(
        "../why/contracts/ingest/platform-sync.schema.json"
    ))?;
    jsonschema::options()
        .should_validate_formats(true)
        .build(&schema)
        .map_err(|error| anyhow!("invalid bundled schema: {error}"))
});

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PlatformSync {
    sender: String,
    platform: String,
    host: RepositoryIdentity,
    scope: RepositoryIdentity,
    completed_at: DateTime<Utc>,
    inventory: Vec<InventoryEntry>,
    heads: Vec<HeadObservation>,
    owner_administrators: Option<OwnerAdministrators>,
    #[serde(default)]
    properties_unknown: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum PropertyValue {
    Text(String),
    List(Vec<String>),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnerAdministrators {
    coverage: AdministratorCoverage,
    read_at: DateTime<Utc>,
    #[serde(default)]
    users: Vec<i64>,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum AdministratorCoverage {
    Known,
    Unknown,
}

impl AdministratorCoverage {
    fn as_str(self) -> &'static str {
        match self {
            Self::Known => "known",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct InventoryEntry {
    name: RepositoryIdentity,
    default_branch: String,
    archived: bool,
    fork: bool,
    last_activity_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    public: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    platform_id: Option<i64>,
    #[serde(
        default,
        deserialize_with = "reported",
        skip_serializing_if = "Option::is_none"
    )]
    ownership_file: Option<Ownership>,
    #[serde(skip_serializing)]
    access: Option<Access>,
    #[serde(default, deserialize_with = "distinct_properties", skip_serializing)]
    properties: Option<BTreeMap<String, PropertyValue>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Access {
    coverage: Coverage,
    read_at: DateTime<Utc>,
    users: Vec<AccessUser>,
}

#[derive(Deserialize, Serialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum Coverage {
    All,
    Administrators,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AccessUser {
    id: i64,
    permission: String,
    administrator: bool,
}

// The path of the ownership file as an inventory entry reports it, `null` included. Stored in the
// recordset as an object, because a bare null would read back like an absent field.
#[derive(Serialize)]
struct Ownership {
    path: Option<String>,
}

// Tells a field that is `null` from one that is absent: the latter leaves the stored value alone.
fn reported<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Ownership>, D::Error> {
    Option::deserialize(deserializer).map(|path| Some(Ownership { path }))
}

fn distinct_properties<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<BTreeMap<String, PropertyValue>>, D::Error> {
    struct Distinct;
    impl<'de> Visitor<'de> for Distinct {
        type Value = BTreeMap<String, PropertyValue>;

        fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
            formatter.write_str("a mapping of property names to values")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut entries: A) -> Result<Self::Value, A::Error> {
            let mut properties = BTreeMap::new();
            while let Some((name, value)) = entries.next_entry()? {
                if properties.insert(name, value).is_some() {
                    return Err(de::Error::custom("duplicate property name"));
                }
            }
            Ok(properties)
        }
    }
    deserializer.deserialize_map(Distinct).map(Some)
}

/// An entry of the sync with its repository.
#[derive(Serialize)]
struct Present<'a, Entry> {
    repository_id: i64,
    #[serde(flatten)]
    entry: &'a Entry,
}

#[derive(Serialize)]
struct PropertyObservation<'a> {
    repository_id: i64,
    name: &'a str,
    properties: &'a BTreeMap<String, PropertyValue>,
    coverage: &'static str,
}

#[derive(Serialize)]
struct AccessRead {
    repository_id: i64,
    coverage: Coverage,
    read_at: DateTime<Utc>,
}

#[derive(Serialize)]
struct AccessGrant<'a> {
    repository_id: i64,
    id: i64,
    permission: &'a str,
    administrator: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct HeadObservation {
    name: RepositoryIdentity,
    branch: String,
    commit_sha: String,
    committed_at: DateTime<Utc>,
    observed_at: DateTime<Utc>,
}

impl PlatformSync {
    pub(crate) fn parse(body: &[u8]) -> Result<Self> {
        // Typed decoding rejects duplicate keys, which a JSON value would silently collapse.
        let mut sync: Self = serde_json::from_slice(body)?;
        let document = serde_json::from_slice(body)?;
        ensure!(is_valid(&VALIDATOR, &document)?, "invalid platform sync");

        for head in &mut sync.heads {
            head.commit_sha.make_ascii_lowercase();
        }

        for entry in &mut sync.inventory {
            for value in entry.properties.iter_mut().flat_map(BTreeMap::values_mut) {
                if let PropertyValue::List(texts) = value {
                    texts.sort();
                }
            }
        }

        let (_, scoped_name) = sync.scope_parts().context("invalid scope")?;
        ensure!(
            !sync.properties_unknown || scoped_name.is_none(),
            "unknown properties outside an owner scope"
        );
        ensure!(
            !sync.properties_unknown
                || sync
                    .inventory
                    .iter()
                    .all(|entry| entry.properties.is_none()),
            "properties reported as unknown"
        );
        if let Some(administrators) = &sync.owner_administrators {
            ensure!(
                scoped_name.is_none(),
                "owner administrators outside an owner scope"
            );
            ensure!(
                administrators.read_at <= sync.completed_at,
                "owner administrators read after the sync completed"
            );
        }
        let mut branches = HashMap::new();
        for entry in &sync.inventory {
            ensure!(
                scoped_name.is_none_or(|name| name == entry.name.as_str()),
                "inventory entry outside the scope"
            );
            ensure!(
                branches
                    .insert(entry.name.as_str(), entry.default_branch.as_str())
                    .is_none(),
                "duplicate inventory entry"
            );
            if let Some(access) = &entry.access {
                ensure!(
                    access.read_at <= sync.completed_at,
                    "access read after the sync completed"
                );
                let mut users = HashSet::new();
                ensure!(
                    access.users.iter().all(|user| users.insert(user.id)),
                    "duplicate access user"
                );
            }
        }
        let mut observed = HashSet::new();
        for head in &sync.heads {
            ensure!(
                branches.get(head.name.as_str()).copied() == Some(head.branch.as_str()),
                "head must match an inventory entry's default branch"
            );
            ensure!(observed.insert(&head.name), "duplicate head observation");
            ensure!(
                head.observed_at <= sync.completed_at,
                "head observed after the sync completed"
            );
        }
        Ok(sync)
    }

    fn scope_parts(&self) -> Option<(&str, Option<&str>)> {
        let (owner, name) = self.scope.split_once('/')?;
        Some((owner, (name != "*").then_some(name)))
    }

    pub(crate) async fn store(
        &self,
        pool: &PgPool,
        config: &OverviewConfig,
    ) -> Result<(), sqlx::Error> {
        let (owner, scoped_name) = self
            .scope_parts()
            .ok_or_else(|| sqlx::Error::Protocol("scope was not validated".into()))?;
        let mut transaction = pool.begin().await?;
        // An owner-wide scope overlaps every single-repository scope for the same owner.
        sqlx::query(
            "select pg_advisory_xact_lock(hashtextextended(
                 concat_ws('/', 'ledger/platform-sync', $1::text, $2::text, $3::text), 0))",
        )
        .bind(&self.platform)
        .bind(&self.host)
        .bind(owner)
        .execute(&mut *transaction)
        .await?;

        let advanced = sqlx::query(
            "insert into collector_heartbeats (sender, platform, host, scope, completed_at)
             values ($1, $2, $3, $4, $5)
             on conflict (sender, platform, host, scope) do update
                 set completed_at = excluded.completed_at
                 where collector_heartbeats.completed_at < excluded.completed_at",
        )
        .bind(&self.sender)
        .bind(&self.platform)
        .bind(&self.host)
        .bind(&self.scope)
        .bind(self.completed_at)
        .execute(&mut *transaction)
        .await?
        .rows_affected()
            > 0;

        if advanced {
            let registration =
                repository_registry::register(&mut transaction, self.sightings(owner)).await?;
            let present: Vec<Present<InventoryEntry>> = self
                .inventory
                .iter()
                .filter_map(|entry| {
                    let repository_id = *registration
                        .repositories
                        .get(&self.full_name(owner, &entry.name))?;
                    Some(Present {
                        repository_id,
                        entry,
                    })
                })
                .collect();
            let deleted = self
                .store_inventory(&mut transaction, owner, scoped_name, &present)
                .await?;
            store_access(&mut transaction, &present).await?;
            self.store_owner_administrators(&mut transaction, owner)
                .await?;
            self.store_properties(&mut transaction, owner, &present)
                .await?;
            self.store_heads(&mut transaction, owner, &registration)
                .await?;
            // Last, so that the locks of the repositories come after those of the heads, as at
            // ingest.
            let mut changed: Vec<i64> = present.iter().map(|entry| entry.repository_id).collect();
            changed.extend(deleted);
            changed.extend(registration.displaced);
            changed.extend(
                policy_requirements::bound_to(&mut transaction, &registration.merged).await?,
            );
            policy_requirements::keep(
                &mut transaction,
                &policy_requirements::Selection::Repositories(&changed),
                config,
            )
            .await?;
        }
        transaction.commit().await
    }

    fn full_name(&self, owner: &str, name: &str) -> String {
        format!("{}/{owner}/{name}", self.host)
    }

    fn sightings(&self, owner: &str) -> Vec<Sighting> {
        self.inventory
            .iter()
            .map(|entry| Sighting {
                platform: self.platform.clone(),
                host: self.host.to_string(),
                name: self.full_name(owner, &entry.name),
                platform_id: entry.platform_id,
                seen_at: self.completed_at,
            })
            .collect()
    }

    /// Stores the sightings and returns the repositories that this sync no longer finds.
    async fn store_inventory(
        &self,
        connection: &mut PgConnection,
        owner: &str,
        scoped_name: Option<&str>,
        present: &[Present<'_, InventoryEntry>],
    ) -> Result<Vec<i64>, sqlx::Error> {
        // A newer covering heartbeat already in storage omitted any repository whose
        // last sighting predates it. Preserve that omission when a late sighting arrives.
        // The ownership file is read as jsonb: an absent field is SQL null, a reported one an
        // object holding the path.
        sqlx::query(
            "with entries as (
                 select * from jsonb_to_recordset($6) as entry(repository_id bigint, name text,
                     default_branch text, archived boolean, fork boolean,
                     last_activity_at timestamptz, public boolean, ownership_file jsonb)
             )
             insert into repository_inventory as current
                 (repository_id, platform, host, owner, name, sender, default_branch, archived,
                  fork, first_seen_at, last_seen_at, last_activity_at, gone_at, gone_sender, public,
                  ownership_file)
             select entry.repository_id, $1, $2, $3, entry.name, $4, entry.default_branch,
                    entry.archived, entry.fork, $5, $5, entry.last_activity_at,
                    omission.completed_at, omission.sender, entry.public,
                    entry.ownership_file ->> 'path'
             from entries as entry
             left join lateral (
                 select completed_at, sender from collector_heartbeats
                 where platform = $1 and host = $2 and completed_at > $5
                   and scope in ($3 || '/*', $3 || '/' || entry.name)
                 order by completed_at, sender
                 limit 1
             ) as omission on true
             on conflict (repository_id) do update
             set owner = excluded.owner,
                 name = excluded.name,
                 sender = excluded.sender,
                 default_branch = excluded.default_branch,
                 archived = excluded.archived,
                 fork = excluded.fork,
                 last_seen_at = excluded.last_seen_at,
                 last_activity_at = excluded.last_activity_at,
                 public = coalesce(excluded.public, current.public),
                 ownership_file = case
                     when (select reported.ownership_file is not null from entries as reported
                           where reported.repository_id = excluded.repository_id)
                     then excluded.ownership_file else current.ownership_file end,
                 gone_at = case when current.gone_at > excluded.last_seen_at
                           then least(current.gone_at, excluded.gone_at) else excluded.gone_at end,
                 gone_sender = case when current.gone_at > excluded.last_seen_at
                                    and (excluded.gone_at is null or current.gone_at <= excluded.gone_at)
                               then current.gone_sender else excluded.gone_sender end
             where current.last_seen_at < excluded.last_seen_at",
        )
        .bind(&self.platform)
        .bind(&self.host)
        .bind(owner)
        .bind(&self.sender)
        .bind(self.completed_at)
        .bind(Json(present))
        .execute(&mut *connection)
        .await?;

        let repositories: Vec<i64> = present.iter().map(|entry| entry.repository_id).collect();
        sqlx::query(
            "update repository_inventory set first_seen_at = $1
             where repository_id = any($2) and first_seen_at > $1",
        )
        .bind(self.completed_at)
        .bind(&repositories)
        .execute(&mut *connection)
        .await?;

        sqlx::query_scalar(
            "update repository_inventory set gone_at = $4, gone_sender = $5
             where platform = $1 and host = $2 and owner = $3 and last_seen_at < $4
               and (gone_at is null or gone_at > $4)
               and ($6::text is null or name = $6) and repository_id <> all($7)
             returning repository_id",
        )
        .bind(&self.platform)
        .bind(&self.host)
        .bind(owner)
        .bind(self.completed_at)
        .bind(&self.sender)
        .bind(scoped_name)
        .bind(&repositories)
        .fetch_all(connection)
        .await
    }

    async fn store_owner_administrators(
        &self,
        connection: &mut PgConnection,
        owner: &str,
    ) -> Result<(), sqlx::Error> {
        let Some(administrators) = &self.owner_administrators else {
            return Ok(());
        };
        // Only a read later than the stored one replaces the list of its owner.
        let replaced = sqlx::query(
            "insert into owner_administrators as current (platform, host, owner, coverage, read_at)
             values ($1, $2, $3, $4, $5)
             on conflict (platform, host, owner) do update
             set coverage = excluded.coverage, read_at = excluded.read_at
             where current.read_at < excluded.read_at",
        )
        .bind(&self.platform)
        .bind(&self.host)
        .bind(owner)
        .bind(administrators.coverage.as_str())
        .bind(administrators.read_at)
        .execute(&mut *connection)
        .await?
        .rows_affected()
            > 0;
        if !replaced {
            return Ok(());
        }
        sqlx::query(
            "delete from owner_administrator_users
             where platform = $1 and host = $2 and owner = $3",
        )
        .bind(&self.platform)
        .bind(&self.host)
        .bind(owner)
        .execute(&mut *connection)
        .await?;
        sqlx::query(
            "insert into owner_administrator_users (platform, host, owner, user_id)
             select $1, $2, $3, user_id from unnest($4::bigint[]) as user_id",
        )
        .bind(&self.platform)
        .bind(&self.host)
        .bind(owner)
        .bind(&administrators.users)
        .execute(connection)
        .await?;
        Ok(())
    }

    async fn store_properties(
        &self,
        connection: &mut PgConnection,
        owner: &str,
        present: &[Present<'_, InventoryEntry>],
    ) -> Result<(), sqlx::Error> {
        let empty = BTreeMap::new();
        let observations: Vec<PropertyObservation> = present
            .iter()
            .filter_map(
                |present| match (&present.entry.properties, self.properties_unknown) {
                    (Some(properties), _) => Some((present, properties, "known")),
                    (None, true) => Some((present, &empty, "unknown")),
                    (None, false) => None,
                },
            )
            .map(|(present, properties, coverage)| PropertyObservation {
                repository_id: present.repository_id,
                name: &present.entry.name,
                properties,
                coverage,
            })
            .collect();
        if observations.is_empty() {
            return Ok(());
        }
        // Only a sync completed after the time since which the stored mapping holds replaces it,
        // and only a changed mapping or coverage is recorded in the history.
        sqlx::query(
            "with observed as (
                 select * from jsonb_to_recordset($5) as observed(repository_id bigint, name text,
                     properties jsonb, coverage text)
             ), changed as (
                 insert into repository_properties as current
                     (repository_id, properties, since, coverage)
                 select repository_id, properties, $4, coverage from observed
                 on conflict (repository_id) do update
                 set properties = excluded.properties,
                     since = excluded.since,
                     coverage = excluded.coverage
                 where current.since < excluded.since
                   and (current.properties, current.coverage)
                       is distinct from (excluded.properties, excluded.coverage)
                 returning repository_id, properties, coverage)
             insert into repository_property_history
                 (repository_id, platform, host, owner, name, properties, coverage, observed_at)
             select changed.repository_id, $1, $2, $3, observed.name, changed.properties,
                    changed.coverage, $4
             from changed join observed using (repository_id)",
        )
        .bind(&self.platform)
        .bind(&self.host)
        .bind(owner)
        .bind(self.completed_at)
        .bind(Json(&observations))
        .execute(connection)
        .await?;
        Ok(())
    }

    async fn store_heads(
        &self,
        connection: &mut PgConnection,
        owner: &str,
        registration: &Registration,
    ) -> Result<(), sqlx::Error> {
        let heads: Vec<Present<HeadObservation>> = self
            .heads
            .iter()
            .filter_map(|entry| {
                let repository_id = *registration
                    .repositories
                    .get(&self.full_name(owner, &entry.name))?;
                Some(Present {
                    repository_id,
                    entry,
                })
            })
            .collect();
        let mut repositories: Vec<i64> = heads.iter().map(|head| head.repository_id).collect();
        repositories.sort_unstable();
        lock_heads(connection, &repositories).await?;
        sqlx::query(concat!(
            "with stored as (
                 insert into repository_head_observations
                     (repository_id, platform, host, owner, name, sender, branch, commit_sha,
                      committed_at, observed_at)
                 select head.repository_id, $1, $2, $3, head.name, $4, head.branch, head.commit_sha,
                        head.committed_at, head.observed_at
                 from jsonb_to_recordset($5) as head(repository_id bigint, name text, branch text,
                     commit_sha text, committed_at timestamptz, observed_at timestamptz)
                 where head.commit_sha is distinct from (
                     select previous.commit_sha
                     from repository_head_observations previous
                     where (previous.repository_id, previous.branch)
                           = (head.repository_id, head.branch)
                       and previous.observed_at < head.observed_at
                     order by previous.observed_at desc, previous.commit_sha desc
                     limit 1
                 )
                 on conflict do nothing
                 returning repository_id, branch, commit_sha, committed_at, observed_at),
             heads as (",
            keep_newest_head!("from stored"),
            ")
             ",
            keep_newest_evidenced_head!(
                "from stored
                 where exists (
                     select 1 from attestations a
                     where a.repository_id = stored.repository_id
                       and a.commit_sha = stored.commit_sha
                       and a.execution_points @> array['check'])"
            )
        ))
        .bind(&self.platform)
        .bind(&self.host)
        .bind(owner)
        .bind(&self.sender)
        .bind(Json(&heads))
        .execute(&mut *connection)
        .await?;
        keep_gaps(connection, &repositories).await
    }
}

/// Makes a sync and the check attestations of the repositories, given in order, see each other,
/// whichever commits second.
async fn lock_heads(
    connection: &mut PgConnection,
    repositories: &[i64],
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "select pg_advisory_xact_lock(hashtextextended('heads/' || id, 0))
         from unnest($1::bigint[]) as id",
    )
    .bind(repositories)
    .execute(connection)
    .await
    .map(drop)
}

async fn keep_gaps(connection: &mut PgConnection, repositories: &[i64]) -> Result<(), sqlx::Error> {
    sqlx::query(keep_observation_gap!(
        "select present.repository_id, evidenced.observed_at, evidenced.branch,
                evidenced.commit_sha
         from unnest($1::bigint[]) as present (repository_id)
         left join repository_current_evidenced_heads as evidenced using (repository_id)
         where exists (select from repository_head_observations as observed
                       where observed.repository_id = present.repository_id)"
    ))
    .bind(repositories)
    .execute(connection)
    .await
    .map(drop)
}

/// Records which heads of a repository have evidence after it received attestations of another one.
pub(crate) async fn keep_evidence(
    connection: &mut PgConnection,
    repository: i64,
) -> Result<(), sqlx::Error> {
    lock_heads(connection, &[repository]).await?;
    sqlx::query(keep_newest_evidenced_head!(
        "from repository_head_observations as observed
         where repository_id = $1
           and exists (
               select 1 from attestations as a
               where a.repository_id = observed.repository_id
                 and a.commit_sha = observed.commit_sha
                 and a.execution_points @> array['check'])"
    ))
    .bind(repository)
    .execute(&mut *connection)
    .await?;
    keep_gaps(connection, &[repository]).await
}

async fn store_access(
    connection: &mut PgConnection,
    present: &[Present<'_, InventoryEntry>],
) -> Result<(), sqlx::Error> {
    let mut reads = Vec::new();
    let mut grants = Vec::new();
    for &Present {
        repository_id,
        entry,
    } in present
    {
        let Some(access) = &entry.access else {
            continue;
        };
        reads.push(AccessRead {
            repository_id,
            coverage: access.coverage,
            read_at: access.read_at,
        });
        grants.extend(access.users.iter().map(|user| AccessGrant {
            repository_id,
            id: user.id,
            permission: &user.permission,
            administrator: user.administrator,
        }));
    }
    if reads.is_empty() {
        return Ok(());
    }
    // Only a read later than the stored one replaces the access of its repository.
    let replaced: Vec<i64> = sqlx::query_scalar(
        "insert into repository_access as current (repository_id, coverage, read_at)
         select repository_id, coverage, read_at
         from jsonb_to_recordset($1) as read(repository_id bigint, coverage text,
             read_at timestamptz)
         on conflict (repository_id) do update
         set coverage = excluded.coverage, read_at = excluded.read_at
         where current.read_at < excluded.read_at
         returning repository_id",
    )
    .bind(Json(&reads))
    .fetch_all(&mut *connection)
    .await?;
    sqlx::query("delete from repository_access_users where repository_id = any($1)")
        .bind(&replaced)
        .execute(&mut *connection)
        .await?;
    sqlx::query(
        "insert into repository_access_users (repository_id, user_id, permission, administrator)
         select repository_id, id, permission, administrator
         from jsonb_to_recordset($1) as grant_(repository_id bigint, id bigint, permission text,
             administrator boolean)
         where repository_id = any($2)",
    )
    .bind(Json(&grants))
    .bind(&replaced)
    .execute(connection)
    .await?;
    Ok(())
}

/// Records the observations of the commit of a check attestation as evidenced heads and, where one
/// changes, the gap behind it, in the transaction that stores the attestation.
pub(crate) async fn record_evidenced_heads(
    connection: &mut PgConnection,
    attestation_id: Uuid,
    repository: i64,
) -> Result<(), sqlx::Error> {
    lock_heads(connection, &[repository]).await?;
    sqlx::query(concat!(
        "with changed as (",
        keep_newest_evidenced_head!(
            "from repository_head_observations as observed
             where (repository_id, commit_sha) in (
                 select repository_id, commit_sha from attestations
                 where id = $1 and execution_points @> array['check'])"
        ),
        " returning repository_id, branch, commit_sha, observed_at)
         ",
        keep_observation_gap!("select * from changed")
    ))
    .bind(attestation_id)
    .execute(connection)
    .await?;
    Ok(())
}
