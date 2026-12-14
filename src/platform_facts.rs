use crate::contract::{Contract, is_valid, parse_schema};
use crate::policy_requirements;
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
                 (platform, host, owner, name, branch, commit_sha, committed_at, observed_at)
             select distinct on (platform, host, owner, name)
                    platform, host, owner, name, branch, commit_sha, committed_at, observed_at ",
            $source,
            " order by platform, host, owner, name, observed_at desc, branch desc, commit_sha desc
             on conflict (platform, host, owner, name) do update set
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
                 (platform, host, owner, name, branch, commit_sha, observed_at)
             select distinct on (platform, host, owner, name)
                    platform, host, owner, name, branch, commit_sha, observed_at ",
            $source,
            " order by platform, host, owner, name, observed_at desc, branch desc, commit_sha desc
             on conflict (platform, host, owner, name) do update set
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
                 (platform, host, owner, name, first_uncovered_at, observed_heads_since_evidence)
             select r.platform, r.host, r.owner, r.name,
                    gap.first_uncovered_at, gap.observed_heads_since_evidence
             from (",
            $repositories,
            ") as r
             cross join lateral (
                 select min(observed.observed_at) as first_uncovered_at,
                        count(*) as observed_heads_since_evidence
                 from repository_head_observations as observed
                 where (observed.platform, observed.host, observed.owner, observed.name) =
                       (r.platform, r.host, r.owner, r.name)
                   and (r.observed_at is null or
                        (observed.observed_at, observed.branch, observed.commit_sha) >
                        (r.observed_at, r.branch, r.commit_sha))
             ) as gap
             on conflict (platform, host, owner, name) do update set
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
    host: String,
    scope: String,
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
    name: String,
    default_branch: String,
    archived: bool,
    fork: bool,
    last_activity_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    public: Option<bool>,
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

#[derive(Serialize)]
struct PropertyObservation<'a> {
    name: &'a str,
    properties: &'a BTreeMap<String, PropertyValue>,
    coverage: &'static str,
}

#[derive(Serialize)]
struct AccessRead<'a> {
    name: &'a str,
    coverage: Coverage,
    read_at: DateTime<Utc>,
}

#[derive(Serialize)]
struct AccessGrant<'a> {
    name: &'a str,
    id: i64,
    permission: &'a str,
    administrator: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct HeadObservation {
    name: String,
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

        sync.host.make_ascii_lowercase();
        if sync.platform == "github" {
            sync.scope.make_ascii_lowercase();
            for entry in &mut sync.inventory {
                entry.name.make_ascii_lowercase();
            }
            for head in &mut sync.heads {
                head.name.make_ascii_lowercase();
            }
        }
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
                scoped_name.is_none_or(|name| name == entry.name),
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

    pub(crate) async fn store(&self, pool: &PgPool) -> Result<(), sqlx::Error> {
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
            self.store_inventory(&mut transaction, owner, scoped_name)
                .await?;
            self.store_access(&mut transaction, owner).await?;
            self.store_owner_administrators(&mut transaction, owner)
                .await?;
            self.store_properties(&mut transaction, owner).await?;
            self.store_heads(&mut transaction, owner).await?;
            self.keep_policy_requirements(&mut transaction, owner)
                .await?;
        }
        transaction.commit().await
    }

    // Last, so that the locks of the repositories come after those of the heads, as at ingest.
    async fn keep_policy_requirements(
        &self,
        connection: &mut PgConnection,
        owner: &str,
    ) -> Result<(), sqlx::Error> {
        let names: Vec<&str> = self
            .inventory
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        policy_requirements::keep(
            connection,
            &policy_requirements::Selection::Named {
                platform: &self.platform,
                host: &self.host,
                owner,
                names: &names,
            },
        )
        .await
    }

    async fn store_inventory(
        &self,
        connection: &mut PgConnection,
        owner: &str,
        scoped_name: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        // A newer covering heartbeat already in storage omitted any repository whose
        // last sighting predates it. Preserve that omission when a late sighting arrives.
        sqlx::query(
            "insert into repository_inventory as current
                 (platform, host, owner, name, sender, default_branch, archived, fork,
                  first_seen_at, last_seen_at, last_activity_at, gone_at, gone_sender, public)
             select $1, $2, $3, entry.name, $4, entry.default_branch, entry.archived, entry.fork,
                    $5, $5, entry.last_activity_at, omission.completed_at, omission.sender, entry.public
             from jsonb_to_recordset($6) as entry(name text, default_branch text,
                 archived boolean, fork boolean, last_activity_at timestamptz,
                 public boolean)
             left join lateral (
                 select completed_at, sender from collector_heartbeats
                 where platform = $1 and host = $2 and completed_at > $5
                   and scope in ($3 || '/*', $3 || '/' || entry.name)
                 order by completed_at, sender
                 limit 1
             ) as omission on true
             on conflict (platform, host, owner, name) do update
             set sender = excluded.sender,
                 default_branch = excluded.default_branch,
                 archived = excluded.archived,
                 fork = excluded.fork,
                 last_seen_at = excluded.last_seen_at,
                 last_activity_at = excluded.last_activity_at,
                 public = coalesce(excluded.public, current.public),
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
        .bind(Json(&self.inventory))
        .execute(&mut *connection)
        .await?;

        let names: Vec<&str> = self
            .inventory
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        sqlx::query(
            "update repository_inventory set first_seen_at = $4
             where platform = $1 and host = $2 and owner = $3 and first_seen_at > $4
               and name = any($5)",
        )
        .bind(&self.platform)
        .bind(&self.host)
        .bind(owner)
        .bind(self.completed_at)
        .bind(&names)
        .execute(&mut *connection)
        .await?;

        sqlx::query(
            "update repository_inventory set gone_at = $4, gone_sender = $5
             where platform = $1 and host = $2 and owner = $3 and last_seen_at < $4
               and (gone_at is null or gone_at > $4)
               and ($6::text is null or name = $6) and name <> all($7)",
        )
        .bind(&self.platform)
        .bind(&self.host)
        .bind(owner)
        .bind(self.completed_at)
        .bind(&self.sender)
        .bind(scoped_name)
        .bind(&names)
        .execute(connection)
        .await?;
        Ok(())
    }

    async fn store_access(
        &self,
        connection: &mut PgConnection,
        owner: &str,
    ) -> Result<(), sqlx::Error> {
        let mut reads = Vec::new();
        let mut grants = Vec::new();
        for entry in &self.inventory {
            let Some(access) = &entry.access else {
                continue;
            };
            reads.push(AccessRead {
                name: &entry.name,
                coverage: access.coverage,
                read_at: access.read_at,
            });
            grants.extend(access.users.iter().map(|user| AccessGrant {
                name: &entry.name,
                id: user.id,
                permission: &user.permission,
                administrator: user.administrator,
            }));
        }
        if reads.is_empty() {
            return Ok(());
        }
        // Only a read later than the stored one replaces the access of its repository.
        let replaced: Vec<String> = sqlx::query_scalar(
            "insert into repository_access as current
                 (platform, host, owner, name, coverage, read_at)
             select $1, $2, $3, read.name, read.coverage, read.read_at
             from jsonb_to_recordset($4) as read(name text, coverage text, read_at timestamptz)
             on conflict (platform, host, owner, name) do update
             set coverage = excluded.coverage, read_at = excluded.read_at
             where current.read_at < excluded.read_at
             returning name",
        )
        .bind(&self.platform)
        .bind(&self.host)
        .bind(owner)
        .bind(Json(&reads))
        .fetch_all(&mut *connection)
        .await?;
        sqlx::query(
            "delete from repository_access_users
             where platform = $1 and host = $2 and owner = $3 and name = any($4)",
        )
        .bind(&self.platform)
        .bind(&self.host)
        .bind(owner)
        .bind(&replaced)
        .execute(&mut *connection)
        .await?;
        sqlx::query(
            "insert into repository_access_users
                 (platform, host, owner, name, user_id, permission, administrator)
             select $1, $2, $3, grant_.name, grant_.id, grant_.permission, grant_.administrator
             from jsonb_to_recordset($4) as grant_(name text, id bigint, permission text,
                 administrator boolean)
             where grant_.name = any($5)",
        )
        .bind(&self.platform)
        .bind(&self.host)
        .bind(owner)
        .bind(Json(&grants))
        .bind(&replaced)
        .execute(connection)
        .await?;
        Ok(())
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
    ) -> Result<(), sqlx::Error> {
        let empty = BTreeMap::new();
        let observations: Vec<PropertyObservation> = self
            .inventory
            .iter()
            .filter_map(|entry| match (&entry.properties, self.properties_unknown) {
                (Some(properties), _) => Some((entry, properties, "known")),
                (None, true) => Some((entry, &empty, "unknown")),
                (None, false) => None,
            })
            .map(|(entry, properties, coverage)| PropertyObservation {
                name: &entry.name,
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
            "with changed as (
                 insert into repository_properties as current
                     (platform, host, owner, name, properties, since, coverage)
                 select $1, $2, $3, observed.name, observed.properties, $4, observed.coverage
                 from jsonb_to_recordset($5) as observed(name text, properties jsonb, coverage text)
                 on conflict (platform, host, owner, name) do update
                 set properties = excluded.properties,
                     since = excluded.since,
                     coverage = excluded.coverage
                 where current.since < excluded.since
                   and (current.properties, current.coverage)
                       is distinct from (excluded.properties, excluded.coverage)
                 returning name, properties, coverage)
             insert into repository_property_history
                 (platform, host, owner, name, properties, coverage, observed_at)
             select $1, $2, $3, name, properties, coverage, $4 from changed",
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
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "select pg_advisory_xact_lock(hashtextextended($1 || '/' || $2 || '/' || name, 0))
             from (select distinct head.name
                   from jsonb_to_recordset($3) as head(name text) order by head.name) as names",
        )
        .bind(&self.host)
        .bind(owner)
        .bind(Json(&self.heads))
        .execute(&mut *connection)
        .await?;
        sqlx::query(concat!(
            "with stored as (
                 insert into repository_head_observations
                     (platform, host, owner, name, sender, branch, commit_sha, committed_at, observed_at)
                 select $1, $2, $3, head.name, $4, head.branch, head.commit_sha, head.committed_at,
                        head.observed_at
                 from jsonb_to_recordset($5) as head(name text, branch text, commit_sha text,
                     committed_at timestamptz, observed_at timestamptz)
                 where head.commit_sha is distinct from (
                     select previous.commit_sha
                     from repository_head_observations previous
                     where (previous.platform, previous.host, previous.owner, previous.name,
                            previous.branch) = ($1, $2, $3, head.name, head.branch)
                       and previous.observed_at < head.observed_at
                     order by previous.observed_at desc, previous.commit_sha desc
                     limit 1
                 )
                 on conflict do nothing
                 returning platform, host, owner, name, branch, commit_sha, committed_at, observed_at),
             heads as (",
            keep_newest_head!("from stored"),
            ")
             ",
            keep_newest_evidenced_head!(
                "from stored
                 where exists (
                     select 1 from attestations a
                     where a.repository = stored.host || '/' || stored.owner || '/' || stored.name
                       and a.commit_sha = stored.commit_sha
                       and a.execution_points @> array['check'])"
            )
        ))
        .bind(&self.platform)
        .bind(&self.host)
        .bind(owner)
        .bind(&self.sender)
        .bind(Json(&self.heads))
        .execute(&mut *connection)
        .await?;
        sqlx::query(keep_observation_gap!(
            "select $1::text as platform, $2::text as host, $3::text as owner, names.name,
                    evidenced.observed_at, evidenced.branch, evidenced.commit_sha
             from (select distinct head.name
                   from jsonb_to_recordset($4) as head(name text)) as names
             left join repository_current_evidenced_heads as evidenced
                 on (evidenced.platform, evidenced.host, evidenced.owner, evidenced.name) =
                    ($1, $2, $3, names.name)"
        ))
        .bind(&self.platform)
        .bind(&self.host)
        .bind(owner)
        .bind(Json(&self.heads))
        .execute(connection)
        .await?;
        Ok(())
    }
}

const BACKFILL_BATCH: i64 = 500;

/// Records the observations of the commit of a check attestation as evidenced heads and, where one
/// changes, the gap behind it. It runs in the transaction that stores the attestation. The lock per
/// repository, which a sync takes too, makes whichever of the two commits second see the other.
pub(crate) async fn record_evidenced_heads(
    connection: &mut PgConnection,
    attestation_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "select pg_advisory_xact_lock(hashtextextended(repository, 0))
         from attestations where id = $1",
    )
    .bind(attestation_id)
    .execute(&mut *connection)
    .await?;
    sqlx::query(concat!(
        "with changed as (",
        keep_newest_evidenced_head!(
            "from repository_head_observations as observed
             where (repository, commit_sha) in (
                 select repository, commit_sha from attestations
                 where id = $1 and execution_points @> array['check'])"
        ),
        " returning platform, host, owner, name, branch, commit_sha, observed_at)
         ",
        keep_observation_gap!("select * from changed")
    ))
    .bind(attestation_id)
    .execute(connection)
    .await?;
    Ok(())
}

type HeadKey = (String, String, String, String);

/// Writes the newest head observation of every repository that the current heads do not hold yet
/// or hold an older one of, in batches of repositories of one transaction each. Returns the number
/// of repositories it went through.
pub async fn backfill_current_heads(pool: &PgPool) -> Result<usize> {
    backfill_by_repository(
        pool,
        keep_newest_head!(
            "from repository_head_observations
             where (platform, host, owner, name) > ($1, $2, $3, $4)
               and (platform, host, owner, name) <= ($5, $6, $7, $8)"
        ),
        false,
    )
    .await
}

/// Writes the newest evidenced head of every repository that the evidenced heads do not hold yet
/// or hold an older one of, in batches of repositories of one transaction each. Returns the
/// number of repositories it went through.
pub async fn backfill_current_evidenced_heads(pool: &PgPool) -> Result<usize> {
    backfill_by_repository(
        pool,
        keep_newest_evidenced_head!(
            "from repository_head_observations as observed
             where (platform, host, owner, name) > ($1, $2, $3, $4)
               and (platform, host, owner, name) <= ($5, $6, $7, $8)
               and exists (
                   select 1 from attestations a
                   where a.repository = observed.repository
                     and a.commit_sha = observed.commit_sha
                     and a.execution_points @> array['check'])"
        ),
        false,
    )
    .await
}

/// Writes the observation gap of every repository from its evidenced head and its history, in
/// batches of repositories of one transaction each. Run it after the evidenced heads are
/// backfilled. It holds the lock of each repository of a batch, which ingest takes too, so that it
/// never replaces a gap with one older than the facts that arrived meanwhile. Returns the number of
/// repositories it went through.
pub async fn backfill_current_observation_gaps(pool: &PgPool) -> Result<usize> {
    backfill_by_repository(
        pool,
        keep_observation_gap!(
            "select observed.platform, observed.host, observed.owner, observed.name,
                    evidenced.observed_at, evidenced.branch, evidenced.commit_sha
             from (select distinct platform, host, owner, name from repository_head_observations
                   where (platform, host, owner, name) > ($1, $2, $3, $4)
                     and (platform, host, owner, name) <= ($5, $6, $7, $8)) as observed
             left join repository_current_evidenced_heads as evidenced
                 on (evidenced.platform, evidenced.host, evidenced.owner, evidenced.name) =
                    (observed.platform, observed.host, observed.owner, observed.name)"
        ),
        true,
    )
    .await
}

const LOCK_REPOSITORIES: &str = "select pg_advisory_xact_lock(
         hashtextextended(host || '/' || owner || '/' || name, 0))
     from (select distinct host, owner, name from repository_head_observations
           where (platform, host, owner, name) > ($1, $2, $3, $4)
             and (platform, host, owner, name) <= ($5, $6, $7, $8)
           order by host, owner, name) as repositories";

// The statement binds the repositories after the previous batch as $1 to $4 and up to the last
// one of this batch as $5 to $8. With `lock` it runs under the lock of each repository of the batch.
async fn backfill_by_repository(
    pool: &PgPool,
    statement: &'static str,
    lock: bool,
) -> Result<usize> {
    let mut after: HeadKey = Default::default();
    let mut repositories = 0;
    loop {
        let batch: Vec<HeadKey> = sqlx::query_as(
            "select distinct platform, host, owner, name from repository_head_observations
             where (platform, host, owner, name) > ($1, $2, $3, $4)
             order by platform, host, owner, name limit $5",
        )
        .bind(&after.0)
        .bind(&after.1)
        .bind(&after.2)
        .bind(&after.3)
        .bind(BACKFILL_BATCH)
        .fetch_all(pool)
        .await
        .context("cannot read the repositories to backfill")?;
        let Some(last) = batch.last() else {
            return Ok(repositories);
        };
        let mut transaction = pool.begin().await?;
        for statement in lock
            .then_some(LOCK_REPOSITORIES)
            .into_iter()
            .chain([statement])
        {
            sqlx::query(statement)
                .bind(&after.0)
                .bind(&after.1)
                .bind(&after.2)
                .bind(&after.3)
                .bind(&last.0)
                .bind(&last.1)
                .bind(&last.2)
                .bind(&last.3)
                .execute(&mut *transaction)
                .await
                .context("cannot backfill the current state of the heads")?;
        }
        transaction.commit().await?;
        repositories += batch.len();
        after = last.clone();
    }
}
