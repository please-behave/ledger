use chrono::TimeDelta;
use serde::Serialize;
use sqlx::{FromRow, PgPool};

/// The version of the release this ledger was built as, or none for any other build.
const RELEASE_VERSION: Option<&str> = option_env!("LEDGER_VERSION");

/// Whether the viewer may sign in, the time zone of the days of this ledger and its release version.
#[derive(FromRow, Serialize)]
pub(crate) struct Access {
    eligible: bool,
    time_zone: String,
    #[sqlx(skip)]
    #[serde(skip_serializing_if = "Option::is_none")]
    ledger_version: Option<&'static str>,
}

/// A viewer may sign in when fresh stored access lists them for any repository that is not gone.
pub(crate) async fn access(
    pool: &PgPool,
    viewer: i64,
    max_age: TimeDelta,
) -> Result<Access, sqlx::Error> {
    let access: Access = sqlx::query_as(
        "select exists (
             select 1
             from repository_access_users as person
             join repository_access as access using (repository_id)
             join repository_inventory as inventory using (repository_id)
             where person.user_id = $1
               and inventory.gone_at is null
               and access.read_at >= now() - make_interval(secs => $2)
         ) as eligible, current_setting('TimeZone') as time_zone",
    )
    .bind(viewer)
    .bind(max_age.as_seconds_f64())
    .fetch_one(pool)
    .await?;
    Ok(Access {
        ledger_version: RELEASE_VERSION,
        ..access
    })
}

/// The registered repositories a viewer may read: those whose fresh stored access lists the viewer,
/// public ones of an owner for whose other repositories the viewer is listed, and the deleted ones
/// of an owner that the viewer administers, as the platform states no access to them any more. A
/// repository that is not marked public is never visible through its owner. The sets are united
/// instead of or-ed, so that the planner can cost each of them. The access rows are compared by
/// identity alone, never by name, so that no repository inherits the viewers of one that had its
/// name before.
macro_rules! visible_repositories_sql {
    ($viewer:literal, $max_age:literal) => {
        concat!(
            "with listed as (
                 select person.repository_id
                 from repository_access_users as person
                 join repository_access as access using (repository_id)
                 where person.user_id = ",
            $viewer,
            "
                   and access.read_at >= now() - make_interval(secs => ",
            $max_age,
            ")
                   and person.repository_id not in (
                       select repository_id
                       from repository_inventory
                       where gone_at is not null))
             select repository_id from listed
             union
             select inventory.repository_id
             from (
                 select distinct platform, host, owner
                 from listed join repository_inventory using (repository_id)
             ) as owners
             join repository_inventory as inventory using (platform, host, owner)
             where coalesce(inventory.public, false) and inventory.gone_at is null
             union
             select inventory.repository_id
             from owner_administrator_users as administrator
             join owner_administrators as administrators using (platform, host, owner)
             join repository_inventory as inventory using (platform, host, owner)
             where administrator.user_id = ",
            $viewer,
            "
               and administrators.coverage = 'known'
               and administrators.read_at >= now() - make_interval(secs => ",
            $max_age,
            ")
               and inventory.gone_at is not null"
        )
    };
}
pub(crate) use visible_repositories_sql;

/// The repositories that no collector has registered and whose name states an owner that the viewer
/// administers (why:DEC-0081). They are in no list, count or policy unless a read asks for them.
macro_rules! unverified_repositories_sql {
    ($viewer:literal, $max_age:literal) => {
        concat!(
            "select unverified.id as repository_id
             from owner_administrator_users as administrator
             join owner_administrators as administrators using (platform, host, owner)
             join repositories as unverified
               on unverified.platform is null
              and split_part(unverified.name, '/', 1) = administrators.host
              and split_part(unverified.name, '/', 2) = administrators.owner
             where administrator.user_id = ",
            $viewer,
            "
               and administrators.coverage = 'known'
               and administrators.read_at >= now() - make_interval(secs => ",
            $max_age,
            ")"
        )
    };
}
pub(crate) use unverified_repositories_sql;

/// The repositories a viewer may read when the condition holds that the read names one, and
/// otherwise the visible ones alone.
macro_rules! named_repositories_sql {
    ($viewer:literal, $max_age:literal, $named:literal) => {
        concat!(
            "select repository_id from (",
            crate::viewer_access::visible_repositories_sql!($viewer, $max_age),
            ") as visible
             union all
             select repository_id from (",
            crate::viewer_access::unverified_repositories_sql!($viewer, $max_age),
            ") as unverified where ",
            $named
        )
    };
}
pub(crate) use named_repositories_sql;

/// The repositories that are the viewer's own: those whose fresh stored access lists the viewer
/// with push access or more and that are not marked gone, the rule of `viewer_permission` on the
/// repository overview. The `mine` selection of the reports and of the attestation history.
macro_rules! pushable_repositories_sql {
    ($viewer:literal, $max_age:literal) => {
        concat!(
            "select repository_id
             from repository_access_users as person
             join repository_access as access using (repository_id)
             join repository_inventory as inventory using (repository_id)
             where person.user_id = ",
            $viewer,
            "
               and access.read_at >= now() - make_interval(secs => ",
            $max_age,
            ")
               and person.permission in ('push', 'maintain', 'admin')
               and inventory.gone_at is null"
        )
    };
}
pub(crate) use pushable_repositories_sql;

/// The viewer whose reads are limited to the repositories they may see, and how old stored access
/// may be. A read adds `visible_repositories_sql!` to its statement and binds both values.
#[derive(Clone, Copy)]
pub struct Visibility {
    pub(crate) viewer: i64,
    pub(crate) max_age_seconds: f64,
}

impl Visibility {
    #[must_use]
    pub fn new(viewer: i64, max_age: TimeDelta) -> Self {
        Self {
            viewer,
            max_age_seconds: max_age.as_seconds_f64(),
        }
    }

    /// The repository that a name leads to, when the viewer may read it.
    pub(crate) async fn repository(
        self,
        pool: &PgPool,
        name: &str,
    ) -> Result<Option<i64>, sqlx::Error> {
        sqlx::query_scalar(concat!(
            "select repository_id from repository_names
             where name = $3 and repository_id in (",
            named_repositories_sql!("$1", "$2", "true"),
            ")"
        ))
        .bind(self.viewer)
        .bind(self.max_age_seconds)
        .bind(name)
        .fetch_optional(pool)
        .await
    }
}
