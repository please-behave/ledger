//! The repositories by their own identity (why:DEC-0081), as the syncs register them.

use chrono::{DateTime, Utc};
use sqlx::postgres::PgConnection;
use sqlx::{AssertSqlSafe, FromRow};

/// The kinds of records that carry the identity of their repository.
const RECORDS: [&str; 9] = [
    "attestations",
    "commit_links",
    "pushes",
    "push_commits",
    "release_facts",
    "deployment_events",
    "repository_monitoring_events",
    "repository_head_observations",
    PROPERTY_HISTORY,
];
const PROPERTY_HISTORY: &str = "repository_property_history";

/// The name under which the records of a table were received.
fn received_name(table: &str) -> String {
    if table == PROPERTY_HISTORY {
        format!("({table}.host || '/' || {table}.owner || '/' || {table}.name)")
    } else {
        format!("{table}.repository")
    }
}

/// A repository as a collector found it: its full name and the number it has at the code host.
#[derive(FromRow)]
pub(crate) struct Sighting {
    pub platform: String,
    pub host: String,
    pub name: String,
    pub platform_id: Option<i64>,
    pub seen_at: DateTime<Utc>,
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
}

/// Registers the present repositories of an owner that the registry does not know as they are.
pub(crate) async fn register_present(
    connection: &mut PgConnection,
    platform: &str,
    host: &str,
    owner: &str,
) -> Result<(), sqlx::Error> {
    let changed: Vec<Sighting> = sqlx::query_as(
        "select i.platform, i.host, i.repository as name, i.platform_id, i.last_seen_at as seen_at
         from repository_inventory as i
         left join repository_names as n on n.name = i.repository
         left join repositories as r on r.id = n.repository_id
         where i.platform = $1 and i.host = $2 and i.owner = $3 and i.gone_at is null
           and (r.platform is null or r.name <> i.repository
                or i.platform_id is distinct from r.platform_id)
         order by i.repository",
    )
    .bind(platform)
    .bind(host)
    .bind(owner)
    .fetch_all(&mut *connection)
    .await?;
    for sighting in &changed {
        register(connection, sighting).await?;
    }
    Ok(())
}

async fn register(connection: &mut PgConnection, seen: &Sighting) -> Result<(), sqlx::Error> {
    // Both locks make the records that arrive under the name wait for its new repository.
    sqlx::query("select pg_advisory_xact_lock(hashtextextended('repository-name/' || $1, 0))")
        .bind(&seen.name)
        .execute(&mut *connection)
        .await?;
    let holder: Option<Registered> = sqlx::query_as(
        "select r.id, r.name, r.platform, r.platform_id, r.named_at
         from repository_names as n join repositories as r on r.id = n.repository_id
         where n.name = $1 for update",
    )
    .bind(&seen.name)
    .fetch_optional(&mut *connection)
    .await?;
    let numbered: Option<Registered> = sqlx::query_as(
        "select id, name, platform, platform_id, named_at from repositories
         where platform = $1 and host = $2 and platform_id = $3 for update",
    )
    .bind(&seen.platform)
    .bind(&seen.host)
    .bind(seen.platform_id)
    .fetch_optional(&mut *connection)
    .await?;

    match (numbered, holder) {
        (Some(known), Some(holder)) if known.id != holder.id && !holder.is_verified() => {
            merge(connection, &holder, &known).await?;
            rename(connection, &known, seen).await
        }
        (Some(known), holder) => {
            let holder_is_newer = holder.is_some_and(|holder| holder.was_named_after(seen));
            if holder_is_newer || known.was_named_after(seen) {
                return Ok(());
            }
            lead_name_to(connection, &seen.name, known.id).await?;
            rename(connection, &known, seen).await
        }
        (None, Some(holder)) if seen.platform_id.is_none() || holder.platform_id.is_none() => {
            complete(connection, &holder, seen).await
        }
        (None, Some(holder)) if holder.was_named_after(seen) => Ok(()),
        (None, _) => {
            let created = create(connection, seen).await?;
            lead_name_to(connection, &seen.name, created).await
        }
    }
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

/// Gives the records of an unverified repository, which has one name, to the one it turned out to be.
async fn merge(
    connection: &mut PgConnection,
    unverified: &Registered,
    known: &Registered,
) -> Result<(), sqlx::Error> {
    for table in RECORDS {
        let name = received_name(table);
        sqlx::query(AssertSqlSafe(format!(
            "update {table} set repository_id = $3 where {name} = $1 and repository_id = $2"
        )))
        .bind(&unverified.name)
        .bind(unverified.id)
        .bind(known.id)
        .execute(&mut *connection)
        .await?;
    }
    lead_name_to(connection, &unverified.name, known.id).await?;
    sqlx::query("delete from repositories where id = $1")
        .bind(unverified.id)
        .execute(connection)
        .await
        .map(drop)
}

/// The names after `after` with a record or an inventory row, in order.
pub(crate) const NAMES: &str = "
    select repository from attestations where repository > $1
    union
    select repository from commit_links where repository > $1
    union
    select repository from pushes where repository > $1
    union
    select repository from release_facts where repository > $1
    union
    select repository from deployment_events where repository > $1
    union
    select repository from repository_monitoring_events where repository > $1
    union
    select repository from repository_inventory where repository > $1
    order by 1 limit $2";

/// Gives the records stored before the identities existed the repository of their name, after
/// registering the repositories that the inventory knows, deleted ones included.
pub(crate) async fn backfill(
    connection: &mut PgConnection,
    names: &[String],
) -> Result<(), sqlx::Error> {
    let known: Vec<Sighting> = sqlx::query_as(
        "select i.platform, i.host, i.repository as name, i.platform_id, i.last_seen_at as seen_at
         from repository_inventory as i
         left join repository_names as n on n.name = i.repository
         left join repositories as r on r.id = n.repository_id
         where i.repository = any($1) and r.platform is null
         order by i.last_seen_at, i.repository",
    )
    .bind(names)
    .fetch_all(&mut *connection)
    .await?;
    for sighting in &known {
        register(connection, sighting).await?;
    }
    sqlx::query("select identify_repository(name) from unnest($1::text[]) as received (name)")
        .bind(names)
        .execute(&mut *connection)
        .await?;
    for table in RECORDS {
        let name = received_name(table);
        sqlx::query(AssertSqlSafe(format!(
            "update {table} set repository_id = n.repository_id
             from repository_names as n
             where {name} = any($1) and n.name = {name} and {table}.repository_id is null"
        )))
        .bind(names)
        .execute(&mut *connection)
        .await?;
    }
    Ok(())
}
