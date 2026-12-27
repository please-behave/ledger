//! What `migrate` would apply, and what has to be true before it applies anything.

use crate::database::MIGRATOR;
use anyhow::{Context, Result, bail, ensure};
use sqlx::{PgConnection, PgPool};

const CONTRACTING: &str = include_str!("../migrations/contracting.txt");
pub const POLICY_TABLES_DROP: i64 = 20_261_229_000_000;

pub struct PendingMigration {
    pub version: i64,
    pub name: &'static str,
    /// Set for a contracting migration only.
    pub oldest_running_release: Option<&'static str>,
}

pub struct Preview {
    pub pending: Vec<PendingMigration>,
    empty_database: bool,
}

impl Preview {
    #[must_use]
    pub fn contracting(&self) -> usize {
        self.pending
            .iter()
            .filter(|migration| migration.oldest_running_release.is_some())
            .count()
    }

    #[must_use]
    pub fn exit_code(&self) -> u8 {
        if self.pending.is_empty() {
            0
        } else if self.empty_database || self.contracting() == 0 {
            10
        } else {
            11
        }
    }
}

#[must_use]
pub fn oldest_running_release(version: i64) -> Option<&'static str> {
    CONTRACTING
        .lines()
        .filter_map(|line| line.split_once(' '))
        .find(|(listed, _)| listed.parse() == Ok(version))
        .map(|(_, release)| release.trim())
}

#[must_use]
pub fn concurrently_created_index(migration: &str) -> Option<&str> {
    let statement = migration
        .lines()
        .find(|line| !line.is_empty() && !line.starts_with("--"))?;
    let (action, rest) = statement.split_once(" index concurrently ")?;
    action
        .starts_with("create")
        .then_some(rest)?
        .split(' ')
        .next()
}

/// Reads only: unlike a migration run it does not even create the migrations table.
pub async fn preview(pool: &PgPool) -> Result<Preview> {
    let recorded: Vec<(i64, bool)> =
        match sqlx::query_as("select version, success from _sqlx_migrations order by version")
            .fetch_all(pool)
            .await
        {
            Err(sqlx::Error::Database(error)) if error.code().as_deref() == Some("42P01") => {
                Vec::new()
            }
            result => result.context("cannot read the applied migrations")?,
        };
    if let Some((version, _)) = recorded.iter().find(|(_, success)| !success) {
        bail!("migration {version} failed earlier and the database needs repair");
    }
    if let Some((version, _)) = recorded
        .iter()
        .find(|(version, _)| !MIGRATOR.iter().any(|known| known.version == *version))
    {
        bail!(
            "the database has migrations this build does not know, such as {version}: \
             use the image of the release that applied them or a newer one"
        );
    }
    let pending = MIGRATOR
        .iter()
        .filter(|migration| {
            migration.migration_type.is_up_migration()
                && !recorded
                    .iter()
                    .any(|(version, _)| *version == migration.version)
        })
        .map(|migration| PendingMigration {
            version: migration.version,
            name: &migration.description,
            oldest_running_release: oldest_running_release(migration.version),
        })
        .collect();
    Ok(Preview {
        pending,
        empty_database: recorded.is_empty(),
    })
}

/// The condition of the migration that drops the version-keyed policy tables, checked
/// before anything is applied so that the refusal leaves the database for release 2.
pub async fn require_converted_policy_registrations(connection: &mut PgConnection) -> Result<()> {
    let (registrations, states): (bool, bool) = sqlx::query_as(
        "select to_regclass('policy_registrations') is not null,
                to_regclass('policy_states') is not null",
    )
    .fetch_one(&mut *connection)
    .await
    .context("cannot inspect the policy storage")?;
    if !registrations {
        return Ok(());
    }
    let unconverted = if states {
        "select exists (
             select 1 from policy_registrations as r
             where not exists (
                 select 1 from policy_states as s
                 where (s.source, s.path, s.ref) = (r.source, r.path, r.ref)
                   and s.registered_at = r.registered_at and s.digest = r.digest))"
    } else {
        "select exists (select 1 from policy_registrations)"
    };
    let remaining: bool = sqlx::query_scalar(unconverted)
        .fetch_one(connection)
        .await
        .context("cannot inspect the policy registrations")?;
    ensure!(
        !remaining,
        "policy registrations without a policy state remain, so nothing was migrated: first run \
         `migrate` of ledger 2 (image ghcr.io/please-behave/ledger:v2.0.0), stop all instances \
         of ledger 1 before any ledger 3 migrates, and those of ledger 2 before ledger 3.1.0 or \
         later migrates"
    );
    Ok(())
}
