use crate::attestation::Envelope;
use crate::commit_link::CommitLink;
use crate::commit_summaries;
use crate::config::{OverviewConfig, TimeZone};
use crate::delivery::{self, Stored};
use crate::deployment_fact::{DeploymentFact, DeploymentOutcome};
use crate::migration_checks;
use crate::platform_facts;
use crate::policy_changes;
use crate::policy_normalization;
use crate::policy_registration::{Policy, PolicySource};
use crate::policy_requirements;
use crate::push::Push;
use crate::registration::{Outcome, OutcomeKind, Rule};
use crate::release_fact::ReleaseFact;
use crate::repository_identity::RepositoryIdentity;
use crate::repository_registry;
use crate::rule_results;
use crate::rule_set_registration::{MemberFailure, RuleSet, SetOutcome};
use crate::target_registration::{TargetOutcome, TargetOutcomeKind, TargetRequest};
use crate::viewer_access::{
    Visibility, named_repositories_sql, pushable_repositories_sql, visible_repositories_sql,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_json::value::RawValue;
use sqlx::migrate::{Migrate, MigrateError, Migration, Migrator};
use sqlx::postgres::PgPoolOptions;
use sqlx::types::Json;
use sqlx::{
    AssertSqlSafe, Connection, FromRow, PgConnection, PgExecutor, PgPool, Postgres, Row,
    Transaction,
};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub(crate) static MIGRATOR: Migrator = sqlx::migrate!();

const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(2);
const CHECK_TIME_ZONE_AGAIN: Duration = Duration::from_secs(5);
const WAIT_FOR_LOCKS: Duration = Duration::from_secs(60);
const PAUSE_BETWEEN_LOCK_ATTEMPTS: Duration = Duration::from_secs(1);

// An older attestation never replaces a newer one, whatever the order in which they commit.
macro_rules! keep_newest_attestation {
    () => {
        "on conflict (repository_id, execution_points, (coalesce(context, ''))) do update set
             attestation_id = excluded.attestation_id, sender = excluded.sender,
             commit_sha = excluded.commit_sha, overall = excluded.overall,
             received_at = excluded.received_at
         where (excluded.received_at, excluded.attestation_id) >
               (repository_current_attestations.received_at,
                repository_current_attestations.attestation_id)"
    };
}

// An older release never replaces a newer one, whatever the order in which they commit.
macro_rules! keep_newest_release {
    () => {
        "on conflict (repository_id) do update set
             version = excluded.version, commit_sha = excluded.commit_sha,
             received_at = excluded.received_at
         where (excluded.received_at, excluded.version) >
               (repository_current_releases.received_at, repository_current_releases.version)"
    };
}

// An older deployment event never replaces a newer one of the same repository and target.
macro_rules! keep_newest_deployment {
    () => {
        "on conflict (repository_id, sender, target_name) do update set
             deployment_event_id = excluded.deployment_event_id, version = excluded.version,
             commit_sha = excluded.commit_sha, received_at = excluded.received_at
         where (excluded.received_at, excluded.deployment_event_id) >
               (repository_current_deployments.received_at,
                repository_current_deployments.deployment_event_id)"
    };
}

pub async fn connect(url: &str) -> Result<PgPool> {
    connect_in(url, &TimeZone::default()).await
}

/// Connects as `connect` does, with the days of the given time zone.
pub async fn connect_in(url: &str, time_zone: &TimeZone) -> Result<PgPool> {
    pool_options(time_zone)
        .connect(url)
        .await
        .context("cannot connect to the database")
}

pub fn connect_lazily(url: &str) -> Result<PgPool> {
    connect_lazily_in(url, &TimeZone::default())
}

pub fn connect_lazily_in(url: &str, time_zone: &TimeZone) -> Result<PgPool> {
    pool_options(time_zone)
        .connect_lazy(url)
        .context("the database URL is invalid")
}

fn pool_options(time_zone: &TimeZone) -> PgPoolOptions {
    let time_zone = time_zone.clone();
    PgPoolOptions::new()
        .acquire_timeout(ACQUIRE_TIMEOUT)
        .after_connect(move |connection, _| {
            let time_zone = time_zone.clone();
            Box::pin(async move {
                configure_connection(connection).await?;
                use_days_of(connection, &time_zone).await
            })
        })
}

/// Makes the days of `time_zone` the days of every statement of the connection. This is the one
/// definition of a day: SQL turns an instant into its day with `::date` and takes the current day
/// from the clock the same way. A day starts one microsecond after the last microsecond of the day
/// before, `(day - interval '1 microsecond')::timestamptz + interval '1 microsecond'`, because
/// midnight itself does not exist or occurs twice in zones that change their clocks at midnight.
async fn use_days_of(
    connection: &mut PgConnection,
    time_zone: &TimeZone,
) -> Result<(), sqlx::Error> {
    sqlx::query("select set_config('TimeZone', $1, false)")
        .bind(time_zone.name())
        .execute(connection)
        .await
        .map(drop)
}

/// Fails when PostgreSQL does not know the time zone, and waits for a database that is not
/// reachable yet. It returns once the name is known.
pub async fn verify_time_zone(url: &str, time_zone: &TimeZone) -> Result<()> {
    if *time_zone == TimeZone::default() {
        return Ok(());
    }
    let known = loop {
        match is_known(url, time_zone).await {
            Ok(known) => break known,
            Err(error) => {
                tracing::warn!(%error, "cannot check the time zone yet and will retry");
                tokio::time::sleep(CHECK_TIME_ZONE_AGAIN).await;
            }
        }
    };
    ensure!(
        known,
        "{} must be an IANA time zone name such as Europe/Berlin, and {:?} is not one",
        crate::settings::TIME_ZONE.name,
        time_zone.name()
    );
    Ok(())
}

async fn is_known(url: &str, time_zone: &TimeZone) -> Result<bool, sqlx::Error> {
    let mut connection = PgConnection::connect(url).await?;
    let known =
        sqlx::query_scalar("select exists (select 1 from pg_timezone_names where name = $1)")
            .bind(time_zone.name())
            .fetch_one(&mut connection)
            .await?;
    connection.close().await?;
    Ok(known)
}

/// The current day.
pub(crate) async fn today(executor: impl PgExecutor<'_>) -> Result<chrono::NaiveDate, sqlx::Error> {
    sqlx::query_scalar("select current_date")
        .fetch_one(executor)
        .await
}

/// Plans every statement with its actual parameter values. The reads filter and page by
/// parameters, so the generic plan PostgreSQL switches to after five executions of a
/// prepared statement is orders of magnitude slower than the custom plan. JIT compilation is
/// off: each statement is planned anew, so it would compile for every execution, which costs
/// more than it saves on statements of this size.
pub async fn configure_connection(connection: &mut sqlx::PgConnection) -> Result<(), sqlx::Error> {
    sqlx::raw_sql("set plan_cache_mode = force_custom_plan; set jit = off")
        .execute(connection)
        .await
        .map(drop)
}

pub async fn migrate(pool: &PgPool) -> Result<()> {
    let mut connection = pool
        .acquire()
        .await
        .context("cannot acquire a migration connection")?;
    // SQLx keeps its session lock when a migration fails, so the connection must not be reused.
    connection.close_on_drop();
    MIGRATOR
        .run(&mut *connection)
        .await
        .context("cannot apply the migrations")
}

pub async fn migrate_with_report(pool: &PgPool) -> Result<Vec<&'static Migration>> {
    let mut connection = pool
        .acquire()
        .await
        .context("cannot acquire a migration connection")?;
    // Hold SQLx's session lock across both reads so concurrent runs cannot claim the same versions.
    connection.close_on_drop();
    connection
        .lock()
        .await
        .context("cannot lock the database for migration")?;

    let applied_versions =
        || sqlx::query_scalar::<_, i64>("select version from _sqlx_migrations where success");
    let before = match applied_versions().fetch_all(&mut *connection).await {
        Err(sqlx::Error::Database(error)) if error.code().as_deref() == Some("42P01") => Vec::new(),
        result => result.context("cannot read applied versions before migration")?,
    };

    if !before.contains(&migration_checks::POLICY_TABLES_DROP) {
        migration_checks::require_converted_policy_registrations(&mut connection).await?;
    }

    drop_unfinished_indexes(&mut connection, &before).await?;
    apply_despite_short_locks(&mut connection).await?;

    let after = applied_versions()
        .fetch_all(&mut *connection)
        .await
        .context("cannot read applied versions after migration")?;
    Ok(MIGRATOR
        .iter()
        .filter(|migration| {
            migration.migration_type.is_up_migration()
                && after.contains(&migration.version)
                && !before.contains(&migration.version)
        })
        .collect())
}

/// An index is built outside a transaction, so an interrupted run leaves it behind unrecorded and
/// the next run would fail on its name.
async fn drop_unfinished_indexes(connection: &mut PgConnection, applied: &[i64]) -> Result<()> {
    let built_outside_transaction = MIGRATOR
        .iter()
        .filter(|migration| migration.no_tx && !applied.contains(&migration.version))
        .filter_map(|migration| {
            migration_checks::concurrently_created_index(migration.sql.as_str())
        });
    for index in built_outside_transaction {
        let exists: bool = sqlx::query_scalar("select to_regclass($1) is not null")
            .bind(index)
            .fetch_one(&mut *connection)
            .await
            .context("cannot look for unfinished indexes")?;
        if exists {
            tracing::warn!(index, "removing the index of an interrupted migration");
            sqlx::raw_sql(AssertSqlSafe(format!("drop index concurrently {index}")))
                .execute(&mut *connection)
                .await
                .context("cannot remove an unfinished index")?;
        }
    }
    Ok(())
}

/// A migration gives up a lock that it does not get at once, so that nobody queues behind it.
/// Another session, such as a backup, can hold that lock for a while.
async fn apply_despite_short_locks(connection: &mut PgConnection) -> Result<()> {
    let began = Instant::now();
    loop {
        match MIGRATOR.run(&mut *connection).await {
            Err(MigrateError::ExecuteMigration(error, version))
                if lock_is_held(&error) && began.elapsed() < WAIT_FOR_LOCKS =>
            {
                tracing::warn!(version, "another session holds a lock, trying again");
                tokio::time::sleep(PAUSE_BETWEEN_LOCK_ATTEMPTS).await;
            }
            result => return result.context("cannot apply the migrations"),
        }
    }
}

fn lock_is_held(error: &sqlx::Error) -> bool {
    const LOCK_NOT_AVAILABLE: &str = "55P03";
    error
        .as_database_error()
        .and_then(sqlx::error::DatabaseError::code)
        .is_some_and(|code| code == LOCK_NOT_AVAILABLE)
}

pub async fn schema_ready(pool: &PgPool) -> bool {
    let applied: Result<Vec<i64>, _> = sqlx::query_scalar(
        "select version from _sqlx_migrations
             where success and to_regclass('repository_monitoring') is not null",
    )
    .fetch_all(pool)
    .await;
    match applied {
        Ok(applied) => MIGRATOR
            .iter()
            .all(|migration| applied.contains(&migration.version)),
        Err(error) => {
            tracing::warn!(%error, "the schema is not ready");
            false
        }
    }
}

pub async fn append_attestation(
    pool: &PgPool,
    envelope: &Envelope,
    document: &Value,
    config: &OverviewConfig,
) -> Result<Stored<Uuid>, sqlx::Error> {
    let id = delivery::attestation_id(envelope.received_at);
    let attestation = &envelope.attestation;
    let mut transaction = pool.begin().await?;
    let repository =
        repository_registry::identify(&mut transaction, &attestation.repository).await?;
    let inserted = sqlx::query(
        "insert into attestations \
         (id, sender, repository, commit_sha, execution_points, overall, schema_version, document, rule_sets, agent, run_id, context, ci_run_url, received_at, delivery_id, repository_id) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, coalesce($14, now()), $15, $16) \
         on conflict (delivery_id) where delivery_id is not null do nothing",
    )
    .bind(id)
    .bind(&envelope.sender)
    .bind(&attestation.repository)
    .bind(&attestation.commit)
    .bind(&attestation.execution_points)
    .bind(attestation.overall.as_str())
    .bind(attestation.schema_version)
    .bind(document)
    .bind(&attestation.rule_sets)
    .bind(&attestation.agent)
    .bind(attestation.run_id.map(|run_id| run_id.0))
    .bind(&attestation.context)
    .bind(&envelope.ci_run_url)
    .bind(envelope.received_at)
    .bind(envelope.delivery_id)
    .bind(repository)
    .execute(&mut *transaction)
    .await?;
    if inserted.rows_affected() == 0 {
        return sqlx::query_scalar("select id from attestations where delivery_id = $1")
            .bind(envelope.delivery_id)
            .fetch_one(&mut *transaction)
            .await
            .map(Stored::Repeated);
    }
    for (position, result) in (0_i32..).zip(&attestation.results) {
        let rule = result.rule.as_ref();
        sqlx::query(
            "insert into attestation_results \
             (attestation_id, position, rule_id, kind, status, rule_source, rule_path, \
              rule_local_id, rule_version, rule_digest, duration_ms) \
             values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
        )
        .bind(id)
        .bind(position)
        .bind(&result.id)
        .bind(result.kind.as_str())
        .bind(result.status.as_str())
        .bind(rule.map(|rule| rule.source.as_str()))
        .bind(rule.map(|rule| rule.path.as_str()))
        .bind(rule.map(|rule| rule.id.as_str()))
        .bind(rule.and_then(|rule| rule.version.as_deref()))
        .bind(rule.and_then(|rule| rule.digest.as_deref()))
        .bind(result.duration_ms)
        .execute(&mut *transaction)
        .await?;
    }
    rule_results::add_attestation(&mut transaction, id).await?;
    commit_summaries::add_attestation(
        &mut transaction,
        id,
        repository,
        attestation.run_id.is_some(),
        attestation.commit.is_some()
            && attestation
                .execution_points
                .iter()
                .any(|point| point == "check"),
    )
    .await?;
    sqlx::query(concat!(
        "insert into repository_current_attestations
         (repository_id, execution_points, context, attestation_id, sender, commit_sha, overall, received_at)
         select repository_id, execution_points, context, id, sender, commit_sha, overall, received_at
         from attestations where id = $1 and commit_sha is not null ",
        keep_newest_attestation!()
    ))
    .bind(id)
    .execute(&mut *transaction)
    .await?;
    platform_facts::record_evidenced_heads(&mut transaction, id, repository).await?;
    record_rule_set_completeness(&mut transaction, id).await?;
    if attestation.commit.is_some()
        && attestation
            .execution_points
            .iter()
            .any(|point| point == "check")
    {
        policy_requirements::keep(
            &mut transaction,
            &policy_requirements::Selection::Repositories(&[repository]),
            config,
        )
        .await?;
    }
    transaction.commit().await?;
    Ok(Stored::New(id))
}

pub(crate) async fn append_commit_links(
    pool: &PgPool,
    link: CommitLink,
) -> Result<(), sqlx::Error> {
    let run_ids: Vec<Uuid> = link.run_ids.into_iter().map(|run_id| run_id.0).collect();
    let mut transaction = pool.begin().await?;
    let repository = repository_registry::identify(&mut transaction, &link.repository).await?;
    sqlx::query(
        "insert into commit_links (run_id, repository, sender, commit_sha, repository_id)
         select run_id, $2, $3, $4, $5 from unnest($1::uuid[]) as runs(run_id)",
    )
    .bind(&run_ids)
    .bind(&link.repository)
    .bind(&link.sender)
    .bind(link.commit)
    .bind(repository)
    .execute(&mut *transaction)
    .await?;
    commit_summaries::add_commit_links(&mut transaction, repository, &link.sender, &run_ids)
        .await?;
    transaction.commit().await
}

/// Appends a push record with its reference updates, its commits and one commit link per commit
/// and run in one transaction, each in the order of the record.
pub(crate) async fn append_push(pool: &PgPool, push: Push) -> Result<Stored<()>, sqlx::Error> {
    let mut transaction = pool.begin().await?;
    let repository = repository_registry::identify(&mut transaction, &push.repository).await?;
    let push_id: Option<i64> = sqlx::query_scalar(
        "insert into pushes
             (repository, sender, run_id, truncated, received_at, delivery_id, repository_id)
         values ($1, $2, $3, $4, coalesce($5, now()), $6, $7)
         on conflict (delivery_id) where delivery_id is not null do nothing
         returning id",
    )
    .bind(&push.repository)
    .bind(&push.sender)
    .bind(push.run_id.map(|run_id| run_id.0))
    .bind(push.truncated)
    .bind(push.received_at)
    .bind(push.delivery_id)
    .bind(repository)
    .fetch_optional(&mut *transaction)
    .await?;
    let Some(push_id) = push_id else {
        return Ok(Stored::Repeated(()));
    };
    let mut names = Vec::new();
    let mut olds = Vec::new();
    let mut news = Vec::new();
    for update in push.ref_updates {
        names.push(update.name);
        olds.push(update.old);
        news.push(update.new);
    }
    sqlx::query(
        "insert into push_ref_updates (push_id, position, ref_name, old_sha, new_sha)
         select $1, (position - 1)::integer, ref_name, old_sha, new_sha
         from unnest($2::text[], $3::text[], $4::text[])
             with ordinality as updates(ref_name, old_sha, new_sha, position)
         order by position",
    )
    .bind(push_id)
    .bind(names)
    .bind(olds)
    .bind(news)
    .execute(&mut *transaction)
    .await?;
    let mut commits = Vec::new();
    let mut linked_runs = Vec::new();
    let mut linked_commits = Vec::new();
    for pushed in push.commits {
        for run_id in pushed.run_ids {
            linked_runs.push(run_id.0);
            linked_commits.push(pushed.commit.clone());
        }
        commits.push(pushed.commit);
    }
    sqlx::query(
        "insert into push_commits (push_id, repository, position, commit_sha, repository_id)
         select $1, $2, (position - 1)::integer, commit_sha, $4
         from unnest($3::text[]) with ordinality as commits(commit_sha, position)
         order by position",
    )
    .bind(push_id)
    .bind(&push.repository)
    .bind(&commits)
    .bind(repository)
    .execute(&mut *transaction)
    .await?;
    sqlx::query(
        "insert into commit_links
             (run_id, repository, sender, commit_sha, push_id, repository_id)
         select run_id, $3, $4, commit_sha, $5, $6
         from unnest($1::uuid[], $2::text[]) with ordinality as links(run_id, commit_sha, position)
         order by position",
    )
    .bind(&linked_runs)
    .bind(linked_commits)
    .bind(&push.repository)
    .bind(&push.sender)
    .bind(push_id)
    .bind(repository)
    .execute(&mut *transaction)
    .await?;
    commit_summaries::add_push(
        &mut transaction,
        push_id,
        repository,
        &push.sender,
        &linked_runs,
        &commits,
    )
    .await?;
    transaction.commit().await?;
    Ok(Stored::New(()))
}

pub(crate) async fn record_release(
    pool: &PgPool,
    fact: &ReleaseFact,
) -> Result<OutcomeKind, sqlx::Error> {
    let mut transaction = pool.begin().await?;
    let repository = repository_registry::identify(&mut transaction, &fact.repository).await?;
    let inserted = sqlx::query(
        "insert into release_facts
             (repository, version, commit_sha, sender, auth_method, repository_id)
         values ($1, $2, $3, $4, $5, $6) on conflict (repository_id, version) do nothing",
    )
    .bind(&fact.repository)
    .bind(&fact.version)
    .bind(&fact.commit)
    .bind(&fact.sender)
    .bind(fact.auth_method.as_str())
    .bind(repository)
    .execute(&mut *transaction)
    .await?;
    if inserted.rows_affected() == 1 {
        sqlx::query(concat!(
            "insert into repository_current_releases
                 (repository_id, version, commit_sha, received_at)
             select repository_id, version, commit_sha, received_at
             from release_facts where repository_id = $1 and version = $2 ",
            keep_newest_release!()
        ))
        .bind(repository)
        .bind(&fact.version)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        return Ok(OutcomeKind::Created);
    }

    // A separate statement sees the winner even if the insert waited for it.
    let stored_commit: String = sqlx::query_scalar(
        "select commit_sha from release_facts where repository_id = $1 and version = $2",
    )
    .bind(repository)
    .bind(&fact.version)
    .fetch_one(&mut *transaction)
    .await?;
    Ok(if stored_commit.eq_ignore_ascii_case(&fact.commit) {
        OutcomeKind::Unchanged
    } else {
        OutcomeKind::Conflict
    })
}

pub(crate) async fn record_deployment(
    pool: &PgPool,
    fact: &DeploymentFact,
) -> Result<Option<DeploymentOutcome>, sqlx::Error> {
    let mut transaction = pool
        .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
        .await?;
    // Lock the target, then read a fresh snapshot to see any report that held the lock first.
    let target: Option<bool> = sqlx::query_scalar(
        "select true from deployment_targets where owner = $1 and name = $2 for no key update",
    )
    .bind(&fact.sender)
    .bind(&fact.target)
    .fetch_optional(&mut *transaction)
    .await?;
    if target.is_none() {
        return Ok(None);
    }
    let repository = repository_registry::identify(&mut transaction, &fact.repository).await?;

    let current: Option<(Option<String>, Option<String>)> = sqlx::query_as(
        "select version, commit_sha from deployment_events
         where sender = $1 and target_name = $2 and repository_id = $3
         order by received_at desc, id desc limit 1",
    )
    .bind(&fact.sender)
    .bind(&fact.target)
    .bind(repository)
    .fetch_optional(&mut *transaction)
    .await?;
    let unchanged = current.is_some_and(|(version, commit)| match (version, commit) {
        (Some(version), _) => fact.version.as_deref() == Some(version.as_str()),
        (_, Some(commit)) => fact
            .commit
            .as_ref()
            .is_some_and(|reported| reported.eq_ignore_ascii_case(&commit)),
        _ => false,
    });
    let outcome = if unchanged {
        DeploymentOutcome::Unchanged
    } else {
        sqlx::query(concat!(
            "with event as (
                 insert into deployment_events
                     (sender, target_name, repository, version, commit_sha, auth_method,
                      repository_id)
                 values ($1, $2, $3, $4, $5, $6, $7)
                 returning id, sender, target_name, repository_id, version, commit_sha, received_at)
             insert into repository_current_deployments
                 (repository_id, sender, target_name, deployment_event_id, version, commit_sha, received_at)
             select repository_id, sender, target_name, id, version, commit_sha, received_at from event ",
            keep_newest_deployment!()
        ))
        .bind(&fact.sender)
        .bind(&fact.target)
        .bind(&fact.repository)
        .bind(&fact.version)
        .bind(&fact.commit)
        .bind(fact.auth_method.as_str())
        .bind(repository)
        .execute(&mut *transaction)
        .await?;
        DeploymentOutcome::Created
    };
    transaction.commit().await?;
    Ok(Some(outcome))
}

/// Removes the newest records that the ledger keeps for the repositories.
pub(crate) async fn forget_current_records(
    connection: &mut PgConnection,
    repositories: &[i64],
) -> Result<(), sqlx::Error> {
    for forgotten in [
        "delete from repository_current_attestations where repository_id = any($1)",
        "delete from repository_current_releases where repository_id = any($1)",
        "delete from repository_current_deployments where repository_id = any($1)",
    ] {
        sqlx::query(forgotten)
            .bind(repositories)
            .execute(&mut *connection)
            .await?;
    }
    Ok(())
}

/// Keeps the newest records of a repository, as ingest does record by record.
pub(crate) async fn keep_current_records(
    connection: &mut PgConnection,
    repository: i64,
) -> Result<(), sqlx::Error> {
    for kept in [
        concat!(
            "insert into repository_current_attestations
                 (repository_id, execution_points, context, attestation_id, sender, commit_sha,
                  overall, received_at)
             select distinct on (execution_points, context)
                    repository_id, execution_points, context, id, sender, commit_sha, overall,
                    received_at
             from attestations where repository_id = $1 and commit_sha is not null
             order by execution_points, context nulls first, received_at desc, id desc ",
            keep_newest_attestation!()
        ),
        concat!(
            "insert into repository_current_releases
                 (repository_id, version, commit_sha, received_at)
             select repository_id, version, commit_sha, received_at
             from release_facts where repository_id = $1
             order by received_at desc, version desc limit 1 ",
            keep_newest_release!()
        ),
        concat!(
            "insert into repository_current_deployments
                 (repository_id, sender, target_name, deployment_event_id, version, commit_sha,
                  received_at)
             select distinct on (sender, target_name)
                    repository_id, sender, target_name, id, version, commit_sha, received_at
             from deployment_events where repository_id = $1
             order by sender, target_name, received_at desc, id desc ",
            keep_newest_deployment!()
        ),
    ] {
        sqlx::query(kept)
            .bind(repository)
            .execute(&mut *connection)
            .await?;
    }
    Ok(())
}

pub(crate) async fn register_targets(
    pool: &PgPool,
    request: TargetRequest,
) -> Result<Vec<TargetOutcome>, sqlx::Error> {
    let (names, descriptions): (Vec<_>, Vec<_>) = request
        .targets
        .iter()
        .map(|target| (target.name.as_str(), target.description.as_deref()))
        .unzip();

    // Keep the first entry for a name and acquire conflicting keys in name order.
    let inserted: Vec<String> = sqlx::query_scalar(
        "insert into deployment_targets (owner, name, description)
         select distinct on (name) $1, name, description
         from unnest($2::text[], $3::text[]) with ordinality as submitted(name, description, position)
         order by name, position
         on conflict (owner, name) do nothing
         returning name",
    )
    .bind(&request.sender)
    .bind(names)
    .bind(descriptions)
    .fetch_all(pool)
    .await?;

    let mut created: HashSet<_> = inserted.into_iter().collect();
    Ok(request
        .targets
        .into_iter()
        .map(|target| TargetOutcome {
            outcome: if created.remove(&target.name) {
                TargetOutcomeKind::Created
            } else {
                TargetOutcomeKind::Unchanged
            },
            name: target.name,
        })
        .collect())
}

macro_rules! version_key {
    ($version:literal) => {
        concat!(
            "array[split_part(",
            $version,
            ", '.', 1)::numeric, split_part(",
            $version,
            ", '.', 2)::numeric, coalesce(nullif(split_part(",
            $version,
            ", '.', 3), '')::numeric, 0)]"
        )
    };
}

macro_rules! alternate_version {
    ($version:literal) => {
        concat!(
            "case split_part(",
            $version,
            ", '.', 3) when '' then (",
            $version,
            ") || '.0' when '0' then left(",
            $version,
            ", -2) end"
        )
    };
}

// Joins the registration of the result `r` as `registration`, for its verification.
macro_rules! join_result_registration {
    () => {
        concat!(
            "left join rule_registrations registration
               on registration.source = r.rule_source and registration.path = r.rule_path
              and registration.id = r.rule_local_id
              and registration.version in (r.rule_version, ",
            alternate_version!("r.rule_version"),
            ")"
        )
    };
}

// Why the result `r` is unverified against `registration`, or null when it is verified. A
// registration in another digest scheme leaves the result unregistered.
macro_rules! unverified_reason {
    () => {
        "case when split_part(r.rule_digest, ':', 1) = split_part(registration.digest, ':', 1)
              then case when r.rule_digest <> registration.digest then 'mismatch' end
              else 'unregistered' end"
    };
}

// The lock of a registration, as `lock_registration` takes it, of each rule version that the
// results of attestation $1 report, in order.
const REPORTED_RULE_LOCKS: &str = concat!(
    "select pg_advisory_xact_lock(hashtextextended(key, 0))
     from (select distinct jsonb_build_array('rule'::text, rule_source, rule_path, rule_local_id, ",
    version_key!("rule_version"),
    ")::text as key
           from attestation_results
           where attestation_id = $1 and rule_version is not null
           order by key) as reported"
);

// The primary key preserves the original spelling, so equivalent spellings share a transaction lock.
async fn lock_registration(
    pool: &PgPool,
    registry: &str,
    source: &str,
    path: &str,
    id: &str,
    version: &str,
) -> Result<Transaction<'static, Postgres>, sqlx::Error> {
    let mut transaction = pool.begin().await?;
    sqlx::query(concat!(
        "select pg_advisory_xact_lock(hashtextextended(
             jsonb_build_array($1::text, $2::text, $3::text, $4::text, ",
        version_key!("$5::text"),
        ")::text, 0))"
    ))
    .bind(registry)
    .bind(source)
    .bind(path)
    .bind(id)
    .bind(version)
    .execute(&mut *transaction)
    .await?;
    Ok(transaction)
}

pub(crate) async fn register_rule(
    pool: &PgPool,
    sender: &str,
    commit: &str,
    rule: &Rule,
    digest: String,
    config: &OverviewConfig,
) -> Result<Outcome, sqlx::Error> {
    let mut transaction = lock_registration(
        pool,
        "rule",
        &rule.source,
        &rule.path,
        &rule.id,
        &rule.version,
    )
    .await?;
    let inserted = sqlx::query(concat!(
        "insert into rule_registrations \
         (source, path, id, version, kind, name, description, blocking, prompt, knowledge, \
          digest, sender, commit_sha, definition, file_manifest) \
         select $1, $2, $3, $4, $5, $6, $7, $8, $9, $10::text::json, $11, $12, $13, $14, $15 \
         where not exists (select from rule_registrations \
             where (source, path, id) = ($1, $2, $3) and version in ($4, ",
        alternate_version!("$4"),
        ")) \
         on conflict (source, path, id, version) do nothing",
    ))
    .bind(&rule.source)
    .bind(&rule.path)
    .bind(&rule.id)
    .bind(&rule.version)
    .bind(rule.kind.as_str())
    .bind(&rule.name)
    .bind(&rule.description)
    .bind(rule.blocking)
    .bind(&rule.prompt)
    .bind(
        rule.knowledge
            .as_deref()
            .map(serde_json::value::RawValue::get),
    )
    .bind(&digest)
    .bind(sender)
    .bind(commit)
    .bind(sqlx::types::Json(&rule.definition))
    .bind(serde_json::json!({"files": rule.files, "shared_files": rule.shared_files}))
    .execute(&mut *transaction)
    .await?;
    if inserted.rows_affected() == 1 {
        recompute_for_registered_rule(&mut transaction, rule, config).await?;
        transaction.commit().await?;
        return Ok(Outcome {
            outcome: OutcomeKind::Created,
            digest,
        });
    }

    let (version, stored_digest): (String, String) = sqlx::query_as(concat!(
        "select version, digest from rule_registrations \
         where (source, path, id) = ($1, $2, $3) and version in ($4, ",
        alternate_version!("$4"),
        ")",
    ))
    .bind(&rule.source)
    .bind(&rule.path)
    .bind(&rule.id)
    .bind(&rule.version)
    .fetch_one(&mut *transaction)
    .await?;
    transaction.commit().await?;
    let matches = if version == rule.version {
        stored_digest == digest
    } else {
        stored_digest
            == rule
                .digest(&version)
                .map_err(|error| sqlx::Error::Encode(error.into()))?
    };
    Ok(if matches {
        Outcome {
            outcome: OutcomeKind::Unchanged,
            digest: stored_digest,
        }
    } else {
        Outcome {
            outcome: OutcomeKind::Conflict,
            digest,
        }
    })
}

pub(crate) async fn register_set(
    pool: &PgPool,
    sender: &str,
    commit: &str,
    set: &RuleSet,
    digest: String,
) -> Result<SetOutcome, sqlx::Error> {
    let members =
        serde_json::to_string(&set.members).map_err(|error| sqlx::Error::Encode(error.into()))?;
    let member_facts = set
        .member_facts()
        .map_err(|error| sqlx::Error::Encode(error.into()))?;
    let failures = sqlx::query_as::<_, MemberFailure>(concat!(
        "select position - 1 as member_index, \
                case when rule.digest is null or rule.digest not like 'v2:%' then 'unregistered' \
                     else 'digest_mismatch' end as reason \
         from json_array_elements($1::text::json) with ordinality as member(item, position) \
         left join rule_registrations rule \
           on rule.source = item->>'source' and rule.path = item->>'path' \
          and rule.id = item->>'id' and rule.version in (item->>'version', ",
        alternate_version!("item->>'version'"),
        ") \
         where rule.digest is distinct from item->>'digest' \
         order by position",
    ))
    .bind(&members)
    .fetch_all(pool)
    .await?;
    if !failures.is_empty() {
        return Ok(SetOutcome::InvalidMembers { failures });
    }

    // Verified rule versions are append-only, so they stay valid through insertion.
    let mut transaction =
        lock_registration(pool, "set", &set.source, &set.path, &set.id, &set.version).await?;
    let inserted = sqlx::query(concat!(
        "insert into rule_set_registrations \
         (source, path, id, version, name, description, knowledge, members, digest, sender, commit_sha, member_facts, definition) \
         select $1, $2, $3, $4, $5, $6, $7::text::json, $8::text::json, $9, $10, $11, $12::text::json, $13 \
         where not exists (select from rule_set_registrations \
             where (source, path, id) = ($1, $2, $3) and version in ($4, ",
        alternate_version!("$4"), ")) \
         on conflict (source, path, id, version) do nothing",
    ))
    .bind(&set.source)
    .bind(&set.path)
    .bind(&set.id)
    .bind(&set.version)
    .bind(&set.name)
    .bind(&set.description)
    .bind(set.knowledge.as_deref().map(RawValue::get))
    .bind(&members)
    .bind(&digest)
    .bind(sender)
    .bind(commit)
    .bind(member_facts)
    .bind(sqlx::types::Json(&set.definition))
    .execute(&mut *transaction)
    .await?;
    let outcome = if inserted.rows_affected() == 1 {
        complete_registered_set(&mut transaction, set).await?;
        OutcomeKind::Created
    } else {
        let stored_digest: String = sqlx::query_scalar(concat!(
            "select digest from rule_set_registrations \
             where (source, path, id) = ($1, $2, $3) and version in ($4, ",
            alternate_version!("$4"),
            ")",
        ))
        .bind(&set.source)
        .bind(&set.path)
        .bind(&set.id)
        .bind(&set.version)
        .fetch_one(&mut *transaction)
        .await?;
        if stored_digest == digest {
            OutcomeKind::Unchanged
        } else {
            OutcomeKind::Conflict
        }
    };
    transaction.commit().await?;
    Ok(SetOutcome::Registered(Outcome { outcome, digest }))
}

pub(crate) async fn register_policy(
    pool: &PgPool,
    sender: &str,
    branch_ref: &str,
    policy: &Policy,
    digest: String,
    config: &OverviewConfig,
) -> Result<Outcome, sqlx::Error> {
    // The time of a state is that of its transaction, as of the history it records. A transaction
    // that began before the current state was registered starts over, so that times follow the
    // order of the registrations.
    let source = RepositoryIdentity::new(&policy.source);
    let (mut transaction, repository, current) = loop {
        let mut transaction = pool.begin().await?;
        let repository = repository_registry::identify(&mut transaction, &source).await?;
        // Registrations of one source are applied one after another.
        sqlx::query(
            "select pg_advisory_xact_lock(hashtextextended(
                 'policy-source/' || jsonb_build_array($1::bigint, $2::text, $3::text)::text, 0))",
        )
        .bind(repository)
        .bind(&policy.path)
        .bind(branch_ref)
        .execute(&mut *transaction)
        .await?;
        let current: Option<(String, bool)> = sqlx::query_as(
            "select digest, registered_at >= now() from policy_states
             where (repository_id, path, ref) = ($1, $2, $3) and became_current
             order by registered_at desc, id desc
             limit 1",
        )
        .bind(repository)
        .bind(&policy.path)
        .bind(branch_ref)
        .fetch_optional(&mut *transaction)
        .await?;
        match current {
            Some((current, true)) if current != digest => transaction.rollback().await?,
            current => break (transaction, repository, current.map(|(digest, _)| digest)),
        }
    };
    let outcome = if current.as_ref() == Some(&digest) {
        OutcomeKind::Unchanged
    } else {
        let state: i64 = sqlx::query_scalar(
            "insert into policy_states
             (source, path, ref, version, commit_sha, document, digest, sender, became_current,
              repository_id)
             values ($1, $2, $3, $4, $5, $6, $7, $8, true, $9)
             returning id",
        )
        .bind(&policy.source)
        .bind(&policy.path)
        .bind(branch_ref)
        .bind(&policy.version)
        .bind(&policy.commit)
        .bind(Json(&policy.document))
        .bind(&digest)
        .bind(sender)
        .bind(repository)
        .fetch_one(&mut *transaction)
        .await?;
        policy_normalization::store(&mut transaction, state, &policy.document).await?;
        policy_requirements::keep(
            &mut transaction,
            &policy_requirements::Selection::BoundTo {
                repository,
                path: &policy.path,
                reference: branch_ref,
            },
            config,
        )
        .await?;
        OutcomeKind::Created
    };
    transaction.commit().await?;
    Ok(Outcome { outcome, digest })
}

#[derive(Serialize, FromRow)]
pub(crate) struct PolicyState {
    pub registration: String,
    version: Option<String>,
    commit: String,
    digest: String,
    registered_at: chrono::DateTime<chrono::Utc>,
    #[serde(skip)]
    pub became_current: bool,
}

/// The states of a policy source, whose name leads to `repository`, the one registered last first.
pub(crate) async fn policy_registrations(
    pool: &PgPool,
    repository: i64,
    source: &PolicySource,
) -> Result<Vec<PolicyState>, sqlx::Error> {
    sqlx::query_as(
        "select id::text as registration, version, commit_sha as commit, digest, registered_at,
                became_current
         from policy_states where (repository_id, path, ref) = ($1, $2, $3)
         order by registered_at desc, id desc",
    )
    .bind(repository)
    .bind(&source.path)
    .bind(&source.branch_ref)
    .fetch_all(pool)
    .await
}

#[derive(Serialize, FromRow)]
pub(crate) struct PolicyRegistration {
    source: String,
    path: String,
    #[serde(rename = "ref")]
    #[sqlx(rename = "ref")]
    branch_ref: String,
    registration: String,
    version: Option<String>,
    commit: String,
    digest: String,
    registered_at: chrono::DateTime<chrono::Utc>,
    document: Json<Value>,
}

/// The state of a policy source, whose name leads to `repository`, that `registration` identifies,
/// whole.
pub(crate) async fn policy_registration(
    pool: &PgPool,
    repository: i64,
    source: &PolicySource,
    registration: i64,
) -> Result<Option<PolicyRegistration>, sqlx::Error> {
    sqlx::query_as(
        "select repository_name(repository_id) as source, path, ref, id::text as registration,
                version, commit_sha as commit, digest, registered_at, document
         from policy_states
         where (repository_id, path, ref) = ($1, $2, $3) and id = $4",
    )
    .bind(repository)
    .bind(&source.path)
    .bind(&source.branch_ref)
    .bind(registration)
    .fetch_optional(pool)
    .await
}

#[derive(Serialize, FromRow)]
pub(crate) struct RuleSummary {
    source: String,
    path: String,
    id: String,
    version: String,
    kind: String,
    owner: String,
    rule_sets: Json<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
}

#[derive(Serialize, FromRow)]
pub(crate) struct RuleVersion {
    #[serde(flatten)]
    #[sqlx(flatten)]
    rule: RuleSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    blocking: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    prompt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    knowledge: Option<Json<Box<RawValue>>>,
    digest: String,
    commit: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    definition: Option<Json<Box<RawValue>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    files: Option<Json<Box<RawValue>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    shared_files: Option<Json<Box<RawValue>>>,
    registered_at: String,
    results: Json<Box<RawValue>>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RegistryScan {
    through: i64,
    pub registrations: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RegistryCursor {
    pub source: String,
    pub path: String,
    pub id: String,
    pub version: String,
    pub scan: RegistryScan,
}

#[derive(Serialize)]
pub(crate) struct RegistryEntry<T> {
    #[serde(flatten)]
    summary: T,
    scan: RegistryScan,
}

#[derive(Serialize, FromRow)]
pub(crate) struct RegisteredRule {
    #[serde(flatten)]
    #[sqlx(flatten)]
    rule: RuleSummary,
    archived: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    latest_version: Option<String>,
}

#[derive(Serialize, FromRow)]
pub(crate) struct RuleSetSummary {
    source: String,
    path: String,
    id: String,
    version: String,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    member_count: i32,
    archived: bool,
}

#[derive(Serialize, FromRow)]
pub(crate) struct RuleSetVersion {
    source: String,
    path: String,
    id: String,
    version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    knowledge: Option<Json<Box<RawValue>>>,
    members: Json<Box<RawValue>>,
    digest: String,
    commit: String,
    registered_at: String,
}

// Matches a case-insensitive substring of the name, local ID or description of one registered version.
fn search_predicate(alias: &str, search: &str) -> String {
    let needle = format!(r#"lower({search} collate pg_catalog."pg_c_utf8")"#);
    let contains = |column: &str| {
        format!(
            r#"strpos(lower(coalesce({alias}.{column}, '') collate pg_catalog."pg_c_utf8"), {needle}) > 0"#
        )
    };
    format!(
        "({search}::text is null or {} or {} or {})",
        contains("name"),
        contains("id"),
        contains("description"),
    )
}

enum Registry {
    Rules,
    RuleSets,
}

// Both reads match the full rule version key against the registered member list.
// The caller selects which Rule Set versions and rule rows participate.
const READ_RULE_MEMBERSHIPS: &str = concat!(
    r#",
    memberships as (
        select rule.source, rule.path, rule.id, rule.version,
               json_agg(json_build_object(
                   'source', sets.source, 'path', sets.path, 'id', sets.id,
                   'version', sets.version, 'name', coalesce(sets.name, sets.id)
               ) order by sets.source collate pg_catalog."C", sets.path collate pg_catalog."C",
                          sets.id collate pg_catalog."C", "#,
    version_key!("sets.version"),
    r#") as rule_sets
        from set_versions sets
        cross join lateral (
            select distinct source, path, id, "#,
    version_key!("version"),
    r#" as version_key
            from json_to_recordset(sets.members) as entry(source text, path text, id text, version text)
        ) member
        join selected_rules rule on (member.source, member.path, member.id, member.version_key)
                                  = (rule.source, rule.path, rule.id, "#,
    version_key!("rule.version"),
    r#")
        group by rule.source, rule.path, rule.id, rule.version
    )
    select selected_rules.*, coalesce(memberships.rule_sets, '[]'::json) as rule_sets
    from selected_rules left join memberships using (source, path, id, version)
"#
);

macro_rules! latest_check_per_repository {
    () => {
        "select newest.repository_id, newest.id, a.rule_sets
         from (select distinct on (repository_id) repository_id, attestation_id as id
               from repository_current_attestations
               where execution_points @> array['check']
               order by repository_id, received_at desc, attestation_id desc) newest
         join attestations a on a.id = newest.id"
    };
}

// Both CTEs are materialized: referenced once, PostgreSQL would inline them into the per-row archive subqueries and evaluate them for every rule.
// A Rule Set is in use while the newest check attestation of a repository the viewer can see binds one of its versions.
const ARCHIVE_STATE: &str = concat!(
    r#"set_in_use as materialized (
        select distinct binding->>'source' as source, binding->>'path' as path,
                        binding->>'id' as id
        from ("#,
    latest_check_per_repository!(),
    r#") a
        cross join lateral jsonb_array_elements(a.rule_sets) as binding
        where binding->'execution_points' ? 'check' and a.repository_id in ("#,
    visible_repositories_sql!("$9", "$10"),
    r#")
    ), set_members as materialized (
        select member.source, member.path, member.id, member.version,
               sets.source as set_source, sets.path as set_path, sets.id as set_id
        from rule_set_registrations sets
        cross join lateral json_to_recordset(sets.members)
            as member(source text, path text, id text, version text)
    )"#
);

const RULE_SET_ARCHIVED: &str = "not exists (
    select 1 from set_in_use u where (u.source, u.path, u.id) = (r.source, r.path, r.id))";

// Local rules never belonged to a set. A rule is archived when its newest version is in no set in use.
const RULE_ARCHIVED: &str = concat!(
    "(exists (
        select 1 from set_members m where (m.source, m.path, m.id) = (r.source, r.path, r.id))
    and not exists (
        select 1 from set_members m
        join set_in_use u on (u.source, u.path, u.id) = (m.set_source, m.set_path, m.set_id)
        where (m.source, m.path, m.id) = (r.source, r.path, r.id)
          and m.version in (newest.newest_version, ",
    alternate_version!("newest.newest_version"),
    ")))"
);

const GREATEST_SET_VERSIONS: &str = concat!(
    ",
    set_versions as (
        select distinct on (source, path, id) source, path, id, version, name, members
        from rule_set_registrations
        order by source, path, id, ",
    version_key!("version"),
    " desc
    )
"
);

pub(crate) struct RegistryRead {
    pub before: Option<RegistryCursor>,
    pub limit: i64,
    pub include_archived: bool,
}

pub(crate) async fn registered_rules(
    pool: &PgPool,
    read: &RegistryRead,
    search: Option<&str>,
    visible: Visibility,
) -> Result<Option<Vec<RegistryEntry<RegisteredRule>>>, sqlx::Error> {
    registry_page(pool, read, search, visible, Registry::Rules).await
}

pub(crate) async fn registered_sets(
    pool: &PgPool,
    read: &RegistryRead,
    visible: Visibility,
) -> Result<Option<Vec<RegistryEntry<RuleSetSummary>>>, sqlx::Error> {
    registry_page(pool, read, None, visible, Registry::RuleSets).await
}

async fn registry_page<T>(
    pool: &PgPool,
    read: &RegistryRead,
    search: Option<&str>,
    visible: Visibility,
    registry: Registry,
) -> Result<Option<Vec<RegistryEntry<T>>>, sqlx::Error>
where
    T: for<'row> FromRow<'row, sqlx::postgres::PgRow> + Send + Unpin,
{
    // Only these fixed SQL fragments vary. Every request value is bound.
    let (table, fields, archived) = match registry {
        Registry::Rules => (
            "rule_registrations",
            "kind, name, sender as owner",
            RULE_ARCHIVED,
        ),
        Registry::RuleSets => (
            "rule_set_registrations",
            "coalesce(name, id) as name, json_array_length(members) as member_count",
            RULE_SET_ARCHIVED,
        ),
    };
    let before = read.before.as_ref();
    let mut transaction = pool.begin().await?;
    sqlx::query("set transaction isolation level repeatable read read only")
        .execute(&mut *transaction)
        .await?;

    // A scan uses an append-only prefix of the registrations. Its count
    // detects a late commit whose registration time falls inside the prefix.
    let search_u = search_predicate("u", "$6");
    let scan_query = format!(
        concat!(
            "select (extract(epoch from max(registered_at)) * 1000000)::bigint, count(*), \
                (select coalesce(name, id) \
                 from {table} where source = $2 and path = $3 and id = $4 \
                   and version in ($5, ",
            alternate_version!("$5"),
            ") \
                   and extract(epoch from registered_at) * 1000000 <= $1::bigint \
                   and not exists (select 1 from {table} u \
                       where (u.source, u.path, u.id) = ($2, $3, $4) \
                         and extract(epoch from u.registered_at) * 1000000 <= $1::bigint \
                         and ",
            version_key!("u.version"),
            " > ",
            version_key!("$5"),
            " \
                         and {search_u})) \
         from {table} \
         where $1::bigint is null or extract(epoch from registered_at) * 1000000 <= $1"
        ),
        table = table,
        search_u = search_u,
    );
    let (through, registrations, anchor): (Option<i64>, i64, Option<String>) =
        sqlx::query_as(AssertSqlSafe(scan_query))
            .bind(before.map(|cursor| cursor.scan.through))
            .bind(before.map(|cursor| &cursor.source))
            .bind(before.map(|cursor| &cursor.path))
            .bind(before.map(|cursor| &cursor.id))
            .bind(before.map(|cursor| &cursor.version))
            .bind(search)
            .fetch_one(&mut *transaction)
            .await?;
    if before.is_some_and(|cursor| {
        through != Some(cursor.scan.through)
            || registrations != cursor.scan.registrations
            || anchor.is_none()
    }) {
        return Ok(None);
    }
    let Some(through) = through else {
        return Ok(Some(Vec::new()));
    };
    let scan = RegistryScan {
        through,
        registrations,
    };

    let (set_versions, select_page) = match registry {
        Registry::Rules => (GREATEST_SET_VERSIONS, READ_RULE_MEMBERSHIPS),
        Registry::RuleSets => ("", "select selected_rules.* from selected_rules"),
    };
    let search_r = search_predicate("r", "$8");
    let page_query = format!(
        concat!(
            r#"with newest as (
               select distinct on (source, path, id) source as n_source, path as n_path,
                      id as n_id, version as newest_version
               from {table}
               where extract(epoch from registered_at) * 1000000 <= $1::bigint
               order by source, path, id, "#,
            version_key!("version"),
            r#" desc
           ), {ARCHIVE_STATE}, greatest as (
               select distinct on (r.source, r.path, r.id)
                      r.source, r.path, r.id, r.version, r.description, {fields},
                      lower(coalesce(r.name, r.id) collate pg_catalog."pg_c_utf8") as sort_name,
                      case when r.version <> newest.newest_version then newest.newest_version end
                          as latest_version,
                      {archived} as archived
               from {table} r
               join newest on (newest.n_source, newest.n_path, newest.n_id)
                            = (r.source, r.path, r.id)
               where extract(epoch from r.registered_at) * 1000000 <= $1::bigint
                 and {search_r}
               order by r.source, r.path, r.id, "#,
            version_key!("r.version"),
            r#" desc
           ), selected_rules as (
               select *
               from greatest
               where ($2::text is null
                      or (sort_name, source collate pg_catalog."C", path collate pg_catalog."C",
                          id collate pg_catalog."C")
                       > (lower($2 collate pg_catalog."pg_c_utf8"), $3, $4, $5))
                 and ($7 or not archived)
               order by sort_name, source collate pg_catalog."C", path collate pg_catalog."C",
                        id collate pg_catalog."C"
               limit $6
           ){set_versions}
           {select_page}
           order by sort_name, selected_rules.source collate pg_catalog."C",
                    selected_rules.path collate pg_catalog."C", selected_rules.id collate pg_catalog."C""#
        ),
        table = table,
        fields = fields,
        archived = archived,
        ARCHIVE_STATE = ARCHIVE_STATE,
        search_r = search_r,
        set_versions = set_versions,
        select_page = select_page,
    );
    let summaries = sqlx::query_as(AssertSqlSafe(page_query))
        .bind(through)
        .bind(anchor)
        .bind(before.map(|cursor| &cursor.source))
        .bind(before.map(|cursor| &cursor.path))
        .bind(before.map(|cursor| &cursor.id))
        .bind(read.limit)
        .bind(read.include_archived)
        .bind(search)
        .bind(visible.viewer)
        .bind(visible.max_age_seconds)
        .fetch_all(&mut *transaction)
        .await?;
    transaction.commit().await?;
    Ok(Some(
        summaries
            .into_iter()
            .map(|summary| RegistryEntry { summary, scan })
            .collect(),
    ))
}

pub(crate) async fn registered_rule_versions(
    pool: &PgPool,
    source: &str,
    path: &str,
    id: &str,
    version: Option<&str>,
    visible: Visibility,
) -> Result<Vec<RuleVersion>, sqlx::Error> {
    let query = format!(
        concat!(
            r#"with versions as (
               with selected_rules as (
                   select source, path, id, version, kind, name, description, blocking, prompt, knowledge,
                          sender as owner, digest, commit_sha as commit,
                          definition, file_manifest->'files' as files,
                          file_manifest->'shared_files' as shared_files,
                          to_char(registered_at at time zone 'utc', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') as registered_at
                   from rule_registrations where source = $1 and path = $2 and id = $3
                     and ($4::text is null or version in ($4, "#,
            alternate_version!("$4"),
            r#"))
               ), set_versions as (
                   select source, path, id, version, name, members from rule_set_registrations
               )
               {READ_RULE_MEMBERSHIPS}
           ), visible as materialized ("#,
            visible_repositories_sql!("$5", "$6"),
            r#"), results as (
               select versions.version,
                      json_agg(json_strip_nulls(json_build_object(
                          'execution_point', point.execution_point, 'runs', point.runs,
                          'failures', point.failures,
                          'last_failure_at', to_char(point.last_failure_at at time zone 'utc',
                                                     'YYYY-MM-DD"T"HH24:MI:SS.US"Z"'),
                          'never_failed', point.failures = 0
                      )) order by point.execution_point collate pg_catalog."C") as results
               from versions
               cross join lateral (
                   select total.execution_point, sum(total.runs)::bigint as runs,
                          sum(total.failures)::bigint as failures,
                          max(total.last_failure_at) as last_failure_at
                   from rule_result_totals total
                   where (total.rule_source, total.rule_path, total.rule_local_id)
                         = (versions.source, versions.path, versions.id)
                     and total.rule_version in (versions.version, "#,
            alternate_version!("versions.version"),
            r#")
                     and total.repository_id in (select repository_id from visible)
                   group by total.execution_point
               ) point
               group by versions.version
           )
           select versions.*, coalesce(results.results, '[]'::json) as results
           from versions left join results using (version)
           order by "#,
            version_key!("versions.version")
        ),
        READ_RULE_MEMBERSHIPS = READ_RULE_MEMBERSHIPS,
    );
    sqlx::query_as(AssertSqlSafe(query))
        .bind(source)
        .bind(path)
        .bind(id)
        .bind(version)
        .bind(visible.viewer)
        .bind(visible.max_age_seconds)
        .fetch_all(pool)
        .await
}

pub(crate) async fn registered_set_versions(
    pool: &PgPool,
    source: &str,
    path: &str,
    id: &str,
    version: Option<&str>,
) -> Result<Vec<RuleSetVersion>, sqlx::Error> {
    sqlx::query_as(concat!(
        r#"select source, path, id, version, name, description, knowledge,
                  case when member_facts is null then members else (
                      select json_agg(member.item::jsonb || coalesce(facts.item::jsonb, '{}') order by member.position)
                      from json_array_elements(members) with ordinality as member(item, position)
                      left join json_array_elements(member_facts) with ordinality as facts(item, position)
                        using (position)
                  ) end as members,
                  digest, commit_sha as commit,
                  to_char(registered_at at time zone 'utc', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') as registered_at
           from rule_set_registrations where source = $1 and path = $2 and id = $3
             and ($4::text is null or version in ($4, "#, alternate_version!("$4"), r#"))
           order by "#, version_key!("version"),
    ))
    .bind(source)
    .bind(path)
    .bind(id)
        .bind(version)
    .fetch_all(pool)
    .await
}

#[derive(Serialize, FromRow)]
pub(crate) struct RuleSetCompliance {
    repository: String,
    version: String,
    registered: bool,
    complete: bool,
    non_passing_members: Json<Value>,
    first_seen_at: Option<String>,
}

#[derive(Serialize, FromRow)]
pub(crate) struct CompletedRuleSets {
    repository: String,
    sets: Json<Value>,
}

macro_rules! rule_set_compliance_query {
    ($prefix:expr, $latest_check:expr, $binding_filter:expr, $select:expr) => {
        concat!(
            "with ",
            $prefix,
            "latest_check as (",
            $latest_check,
            "), bindings as (
                 select distinct on (a.id, binding->>'source', binding->>'path', binding->>'id', ",
            version_key!("binding->>'version'"), ") a.repository_id, a.id as attestation_id,
                        binding->>'source' as source, binding->>'path' as path,
                        binding->>'id' as id, binding->>'version' as version
                 from latest_check a
                 cross join lateral jsonb_array_elements(a.rule_sets) with ordinality as b(binding, position)
                 where binding->'execution_points' ? 'check' ",
            $binding_filter,
            " order by a.id, binding->>'source', binding->>'path', binding->>'id', ",
            version_key!("binding->>'version'"), ", position
             ), compliance as (
                 select b.*, coalesce(s.name, b.id) as name, s.version is not null as registered,
                        s.version is not null and failures.members is null as complete,
                        coalesce(failures.members, '[]'::json) as non_passing_members
                 from bindings b
                 left join rule_set_registrations s
                   on (s.source, s.path, s.id) = (b.source, b.path, b.id)
                  and s.version in (b.version, ", alternate_version!("b.version"), ")
                 cross join lateral (
                     select json_agg(jsonb_build_object(
                         'source', member->>'source', 'path', member->>'path',
                         'id', member->>'id', 'version', member->>'version',
                         'status', coalesce(result.status, 'NOT_RUN')
                     ) || case when result.verification is null then '{}'::jsonb
                               else jsonb_build_object('verification', result.verification) end
                     order by m.position, result.status, result.verification) as members
                     from json_array_elements(s.members) with ordinality as m(member, position)
                     left join json_array_elements(s.member_facts) with ordinality as f(facts, position)
                       on f.position = m.position
                     left join lateral (
                         select distinct r.status,
                                case when r.status = 'PASS' then ", unverified_reason!(), " end
                                    as verification
                         from attestation_results r ", join_result_registration!(), "
                         where r.attestation_id = b.attestation_id
                           and r.rule_source = member->>'source'
                           and r.rule_path = member->>'path'
                           and r.rule_local_id = member->>'id'
                     ) result on true
                     where (result.status is distinct from 'PASS' or result.verification is not null)
                       and (member->>'enabled')::boolean is not false
                       and (f.facts->'execution_points' is null
                            or (f.facts->'execution_points')::jsonb ? 'check')
                       and not (coalesce(result.status, 'NOT_RUN') = 'NOT_RUN'
                                and coalesce((f.facts->>'file_change_triggers')::boolean, false))
                 ) failures
             ) ",
            $select
        )
    };
}

pub(crate) async fn rule_set_compliance(
    pool: &PgPool,
    source: &str,
    path: &str,
    id: &str,
    version: Option<&str>,
    visible: Visibility,
) -> Result<Vec<RuleSetCompliance>, sqlx::Error> {
    sqlx::query_as(concat!(
        "select r.name as repository, version, registered, complete, non_passing_members,
                (select to_char(min(seen.first_seen_at) at time zone 'utc',
                                'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
                 from rule_set_versions_seen as seen
                 where seen.repository_id = bound.repository_id
                   and (seen.rule_set_source, seen.rule_set_path, seen.rule_set_id) = ($1, $2, $3)
                   and seen.version in (bound.version, ",
        alternate_version!("bound.version"),
        ")) as first_seen_at
         from repository_current_rule_set_completeness as bound
         join repositories as r on r.id = bound.repository_id
         where (rule_set_source, rule_set_path, rule_set_id) = ($1, $2, $3)
           and repository_id in (",
        visible_repositories_sql!("$4", "$6"),
        ")
           and ($5::text is null or version in ($5, ",
        alternate_version!("$5"),
        "))
         order by r.name, r.id, ",
        version_key!("version")
    ))
    .bind(source)
    .bind(path)
    .bind(id)
    .bind(visible.viewer)
    .bind(version)
    .bind(visible.max_age_seconds)
    .fetch_all(pool)
    .await
}

const MAX_RULE_USAGE_ENTRIES: i64 = 500;

/// The versions of one rule that the newest check attestation of each visible repository that is
/// neither archived nor deleted reports, as the response of the rule usage read. The results are read by
/// attestation, which `offset 0` keeps the planner from turning into a scan of all of them.
pub(crate) async fn rule_usage(
    pool: &PgPool,
    source: &str,
    path: &str,
    id: &str,
    version: Option<&str>,
    visible: Visibility,
) -> Result<Value, sqlx::Error> {
    sqlx::query_scalar(concat!(
        "with visible as materialized (",
        visible_repositories_sql!("$5", "$6"),
        "), latest_check as (
             select distinct on (c.repository_id) c.repository_id, c.attestation_id, c.received_at
             from repository_current_attestations as c
             join repository_inventory as i on i.repository_id = c.repository_id
                  and not i.archived and i.gone_at is null
             where 'check' = any(c.execution_points)
               and c.repository_id in (select repository_id from visible)
             order by c.repository_id, c.received_at desc, c.attestation_id desc
         ), found as (
             select l.repository_id, l.attestation_id, l.received_at, r.status,
                    coalesce(r.rule_version, '') as version,
                    case when coalesce(r.rule_version, '') = '' then array[]::numeric[]
                         else ",
        version_key!("r.rule_version"),
        " end as key,
                    ",
        unverified_reason!(),
        " as reason
             from latest_check as l
             cross join lateral (
                 select * from attestation_results
                 where attestation_id = l.attestation_id
                 offset 0
             ) as r ",
        join_result_registration!(),
        " where coalesce(r.rule_source, '') = $1 and coalesce(r.rule_path, '') = $2
               and coalesce(r.rule_local_id, r.rule_id) = $3
               and ($4::text is null or coalesce(r.rule_version, '') in ($4, ",
        alternate_version!("$4::text"),
        "))
         ), worst as (
             select distinct on (repository_id, key) *
             from found
             order by repository_id, key,
                      array_position(array['ERROR', 'FAIL', 'WARN', 'NOT_RUN', 'PASS'], status),
                      reason nulls last
         ), entries as (
             select *, min(version) over (partition by key) as spelling from worst
         )
         select json_build_object(
             'total', (select count(*) from entries),
             'versions', coalesce((
                 select json_agg(json_build_object('version', version, 'repositories', repositories)
                                 order by key)
                 from (select key, min(spelling) as version, count(*) as repositories
                       from entries group by key) as versions), '[]'),
             'entries', coalesce((
                 select json_agg(json_build_object(
                            'repository', repository, 'version', spelling, 'status', status,
                            'verification', case when reason is null
                                then json_build_object('status', 'verified')
                                else json_build_object('status', 'unverified', 'reason', reason) end,
                            'attestation', attestation_id,
                            'received_at', to_char(received_at at time zone 'utc',
                                                   'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                            'first_run_at', to_char(ran.first_run_at at time zone 'utc',
                                                    'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                            'version_first_run_at',
                                to_char(ran.version_first_run_at at time zone 'utc',
                                        'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'))
                        order by key, repository collate \"C\")
                 from (select entries.*, r.name as repository
                       from entries join repositories as r on r.id = entries.repository_id
                       order by key, r.name collate \"C\" limit $7) as listed
                 cross join lateral (
                     select min(t.first_run_at) as first_run_at,
                            min(t.first_run_at) filter (where t.rule_version in (
                                listed.version, ",
        alternate_version!("listed.version"),
        ")) as version_first_run_at
                     from rule_result_totals as t
                     where (t.repository_id, t.rule_source, t.rule_path, t.rule_local_id)
                           = (listed.repository_id, $1, $2, $3)
                 ) as ran), '[]'))"
    ))
    .bind(source)
    .bind(path)
    .bind(id)
    .bind(version)
    .bind(visible.viewer)
    .bind(visible.max_age_seconds)
    .bind(MAX_RULE_USAGE_ENTRIES)
    .fetch_one(pool)
    .await
}

pub(crate) async fn completed_rule_sets(
    pool: &PgPool,
    visible: Visibility,
) -> Result<Vec<CompletedRuleSets>, sqlx::Error> {
    sqlx::query_as(concat!(
        "select r.name as repository, json_agg(json_build_object(
             'source', c.rule_set_source, 'path', c.rule_set_path, 'id', c.rule_set_id,
             'version', c.version, 'name', coalesce(s.name, c.rule_set_id)
         ) order by c.rule_set_source, c.rule_set_path, c.rule_set_id, ",
        version_key!("c.version"),
        ") as sets
         from repository_current_rule_set_completeness c
         join repositories r on r.id = c.repository_id
         join rule_set_registrations s
           on (s.source, s.path, s.id) = (c.rule_set_source, c.rule_set_path, c.rule_set_id)
          and s.version in (c.version, ",
        alternate_version!("c.version"),
        ")
         where c.complete and c.repository_id in (",
        visible_repositories_sql!("$1", "$2"),
        ")
         group by r.id order by r.name, r.id"
    ))
    .bind(visible.viewer)
    .bind(visible.max_age_seconds)
    .fetch_all(pool)
    .await
}

// A bound set is locked as its registration is, so an ingest and a registration of the same set
// version commit one after the other and the second sees the first.
const BOUND_SET_LOCK_KEYS: &str = concat!(
    "select distinct jsonb_build_array('set'::text, binding->>'source', binding->>'path',
                                      binding->>'id', ",
    version_key!("binding->>'version'"),
    ")::text as key
     from attestations a
     cross join lateral jsonb_array_elements(a.rule_sets) as binding
     where a.id = any($1) and binding->'execution_points' ? 'check'
     order by key"
);

const STORE_COMPLETENESS: &str = rule_set_compliance_query!(
    "",
    "select repository_id, id, rule_sets from attestations where id = any($1)",
    "",
    "insert into repository_current_rule_set_completeness
         (repository_id, rule_set_source, rule_set_path, rule_set_id, version, attestation_id,
          registered, complete, non_passing_members)
     select repository_id, source, path, id, version, attestation_id, registered, complete,
            non_passing_members::jsonb
     from compliance"
);

// Rows that were stored as unregistered bind the version exactly when its set and spelling match.
const COMPLETE_REGISTERED_SET: &str = rule_set_compliance_query!(
    "",
    concat!(
        "select a.repository_id, a.id, a.rule_sets from attestations a
         where a.id in (
             select attestation_id from repository_current_rule_set_completeness
             where (rule_set_source, rule_set_path, rule_set_id) = ($1, $2, $3)
               and not registered and version in ($4, ",
        alternate_version!("$4::text"),
        "))"
    ),
    concat!(
        "and (binding->>'source', binding->>'path', binding->>'id') = ($1, $2, $3)
         and binding->>'version' in ($4, ",
        alternate_version!("$4::text"),
        ")"
    ),
    "update repository_current_rule_set_completeness c
     set registered = k.registered, complete = k.complete,
         non_passing_members = k.non_passing_members::jsonb
     from compliance k
     where (c.repository_id, c.rule_set_source, c.rule_set_path, c.rule_set_id, c.version,
            c.attestation_id) = (k.repository_id, k.source, k.path, k.id, k.version, k.attestation_id)"
);

/// Keeps the completeness of the Rule Sets bound in the newest check attestation of the
/// repository of a stored attestation. It runs in the transaction that stores the attestation.
pub(crate) async fn record_rule_set_completeness(
    connection: &mut PgConnection,
    attestation_id: Uuid,
) -> Result<(), sqlx::Error> {
    let repository: Option<i64> = sqlx::query_scalar(
        "select repository_id from attestations
         where id = $1 and commit_sha is not null and execution_points @> array['check']",
    )
    .bind(attestation_id)
    .fetch_optional(&mut *connection)
    .await?;
    let Some(repository) = repository else {
        return Ok(());
    };
    sqlx::query(REPORTED_RULE_LOCKS)
        .bind(attestation_id)
        .execute(&mut *connection)
        .await?;
    refresh_rule_set_completeness(connection, repository).await
}

// Replaces the rows of a repository with those of its newest check attestation unless they are
// of that attestation or of a newer one. The lock per repository makes whichever of two ingests
// of the repository commits second see the other.
pub async fn refresh_rule_set_completeness(
    connection: &mut PgConnection,
    repository: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query("select pg_advisory_xact_lock(hashtextextended('completeness/' || $1::bigint, 0))")
        .bind(repository)
        .execute(&mut *connection)
        .await?;
    let newest: Option<Uuid> = sqlx::query_scalar(
        "select attestation_id from repository_current_attestations
         where repository_id = $1 and execution_points @> array['check']
         order by received_at desc, attestation_id desc limit 1",
    )
    .bind(repository)
    .fetch_optional(&mut *connection)
    .await?;
    let Some(newest) = newest else {
        return Ok(());
    };
    let kept: bool = sqlx::query_scalar(
        "select exists (
             select 1 from repository_current_rule_set_completeness c
             join attestations kept on kept.id = c.attestation_id
             join attestations newest on newest.id = $2
             where c.repository_id = $1
               and (kept.received_at, kept.id) >= (newest.received_at, newest.id))",
    )
    .bind(repository)
    .bind(newest)
    .fetch_one(&mut *connection)
    .await?;
    if kept {
        return Ok(());
    }
    store_rule_set_completeness(connection, &[repository], &[newest]).await
}

// Locks the bound sets of the attestations, then replaces the rows of the repositories with theirs.
async fn store_rule_set_completeness(
    connection: &mut PgConnection,
    repositories: &[i64],
    attestations: &[Uuid],
) -> Result<(), sqlx::Error> {
    let keys: Vec<String> = sqlx::query_scalar(BOUND_SET_LOCK_KEYS)
        .bind(attestations)
        .fetch_all(&mut *connection)
        .await?;
    for key in keys {
        sqlx::query("select pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(key)
            .execute(&mut *connection)
            .await?;
    }
    sqlx::query(
        "delete from repository_current_rule_set_completeness where repository_id = any($1)",
    )
    .bind(repositories)
    .execute(&mut *connection)
    .await?;
    sqlx::query(STORE_COMPLETENESS)
        .bind(attestations)
        .execute(connection)
        .await?;
    Ok(())
}

/// Recomputes the rows of the repositories from their newest check attestations, also where the
/// rows are of that attestation, since a registration can change how its results verify. It takes
/// the locks of an ingest of the repositories, every lock of one kind before the next, in order.
pub async fn recompute_rule_set_completeness(
    connection: &mut PgConnection,
    repositories: &[i64],
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "select pg_advisory_xact_lock(hashtextextended('completeness/' || id, 0))
         from (select distinct id from unnest($1::bigint[]) as id order by id) as locked",
    )
    .bind(repositories)
    .execute(&mut *connection)
    .await?;
    let newest: Vec<Uuid> = sqlx::query_scalar(
        "select distinct on (repository_id) attestation_id from repository_current_attestations
         where repository_id = any($1) and execution_points @> array['check']
         order by repository_id, received_at desc, attestation_id desc",
    )
    .bind(repositories)
    .fetch_all(&mut *connection)
    .await?;
    store_rule_set_completeness(connection, repositories, &newest).await
}

// The repositories whose kept rows rest on a result of the rule version $1 to $4, where the set is
// unregistered, so that a registration of it that commits first is seen, or has the rule as member.
const REPOSITORIES_REPORTING_RULE: &str = concat!(
    "select distinct c.repository_id from repository_current_rule_set_completeness c
     where exists (
         select from attestation_results r
         where r.attestation_id = c.attestation_id
           and (r.rule_source, r.rule_path, r.rule_local_id) = ($1, $2, $3)
           and r.rule_version in ($4, ",
    alternate_version!("$4::text"),
    "))
       and (not c.registered or exists (
         select from rule_set_registrations s
         cross join json_array_elements(s.members) as member
         where (s.source, s.path, s.id) = (c.rule_set_source, c.rule_set_path, c.rule_set_id)
           and s.version in (c.version, ",
    alternate_version!("c.version"),
    ")
           and (member->>'source', member->>'path', member->>'id') = ($1, $2, $3)))
     order by c.repository_id"
);

// Runs in the transaction that registers the rule version, which holds its lock: an ingest that
// reports the version takes that lock first, so whichever of the two commits second sees the other.
async fn recompute_for_registered_rule(
    connection: &mut PgConnection,
    rule: &Rule,
    config: &OverviewConfig,
) -> Result<(), sqlx::Error> {
    let repositories: Vec<i64> = sqlx::query_scalar(REPOSITORIES_REPORTING_RULE)
        .bind(&rule.source)
        .bind(&rule.path)
        .bind(&rule.id)
        .bind(&rule.version)
        .fetch_all(&mut *connection)
        .await?;
    if repositories.is_empty() {
        return Ok(());
    }
    recompute_rule_set_completeness(connection, &repositories).await?;
    policy_requirements::keep(
        connection,
        &policy_requirements::Selection::Repositories(&repositories),
        config,
    )
    .await
}

// Runs in the transaction that registers the version, which holds the lock of the set version.
async fn complete_registered_set(
    connection: &mut PgConnection,
    set: &RuleSet,
) -> Result<(), sqlx::Error> {
    sqlx::query(COMPLETE_REGISTERED_SET)
        .bind(&set.source)
        .bind(&set.path)
        .bind(&set.id)
        .bind(&set.version)
        .execute(connection)
        .await
        .map(drop)
}

macro_rules! latest_commit_check_sql {
    ($columns:literal, $key:literal) => {
        concat!(
            "select ",
            $columns,
            " from attestations
             where (repository_id, commit_sha) = (",
            $key,
            ")
               and execution_points @> array['check']
             order by received_at desc, id desc limit 1"
        )
    };
}

// Select one attestation for each requested pair before evaluating its bindings.
macro_rules! commit_evidence_query {
    ($prefix:expr, $select:expr) => {
        rule_set_compliance_query!(
            $prefix,
            concat!(
                "select k.repository_id, k.commit_sha, a.* from evidence_keys k cross join lateral (",
                latest_commit_check_sql!(
                    "id, overall, received_at, sender, rule_sets, document->>'auth_method' as auth_method",
                    "k.repository_id, k.commit_sha"
                ),
                ") a"
            ),
            "",
            $select
        )
    };
}

#[derive(Serialize, FromRow)]
pub(crate) struct CommitEvidence {
    id: String,
    overall: String,
    received_at: String,
    sender: String,
    auth_method: Option<String>,
    rule_sets: Json<Value>,
}

pub(crate) async fn commit_evidence(
    pool: &PgPool,
    repository: i64,
    commit: &str,
) -> Result<Option<CommitEvidence>, sqlx::Error> {
    sqlx::query_as(commit_evidence_query!(
        "evidence_keys as (select $1::bigint as repository_id, $2::text as commit_sha), ",
        concat!(r#"select id::text as id, overall, sender, auth_method,
                  to_char(received_at at time zone 'utc', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') as received_at,
                  coalesce((
                      select json_agg(json_build_object(
                          'source', source, 'path', path, 'id', id, 'version', version, 'name', name,
                          'registered', registered, 'complete', complete,
                          'non_passing_members', non_passing_members
                      ) order by source, path, id, "#, version_key!("version"), r#")
                      from compliance
                  ), '[]'::json) as rule_sets
           from latest_check"#)
    ))
    .bind(repository)
    .bind(commit)
    .fetch_optional(pool)
    .await
}

#[derive(Serialize, FromRow)]
pub(crate) struct Release {
    #[serde(skip)]
    repository_id: i64,
    repository: String,
    version: String,
    commit: String,
    received_at: String,
    #[serde(skip)]
    day: chrono::NaiveDate,
    sender: String,
    auth_method: String,
    #[sqlx(skip)]
    #[serde(skip_serializing_if = "Option::is_none")]
    verdict: Option<Value>,
}

// The verdict of each release `(repository, commit, day)` of $1 to $3, evaluated for all of them
// together, for the viewer $4 with $5 as the greatest age of their access.
const RELEASE_VERDICTS: &str = rule_set_compliance_query!(
    concat!(
        "visible as (",
        visible_repositories_sql!("$4", "$5"),
        "), verdict_releases as (
         select distinct repository_id, commit_sha, day
         from unnest($1::bigint[], $2::text[], $3::date[]) as v(repository_id, commit_sha, day)
     ), evidence_keys as (select distinct repository_id, commit_sha from verdict_releases), "
    ),
    concat!(
        "select k.repository_id, k.commit_sha, a.* from evidence_keys k cross join lateral (",
        latest_commit_check_sql!("id, rule_sets", "k.repository_id, k.commit_sha"),
        ") a"
    ),
    "",
    concat!(", ", include_str!("release_verdict.sql"))
);

#[derive(FromRow)]
struct VerdictRow {
    repository_id: i64,
    commit_sha: String,
    day: chrono::NaiveDate,
    not_knowable: bool,
    required: i64,
    waived: i64,
    met: i64,
    sets: Json<Value>,
}

impl VerdictRow {
    /// The verdict, with the list of the required Rule Sets behind its counts when `with_sets`.
    fn verdict(&self, with_sets: bool) -> Value {
        let state = if self.not_knowable {
            "not_knowable"
        } else if self.met == self.required - self.waived {
            "full"
        } else {
            "not_full"
        };
        let counted = |count: i64| (!self.not_knowable).then_some(count);
        let mut verdict = serde_json::json!({
            "state": state,
            "required": counted(self.required),
            "met": counted(self.met),
            "waived": counted(self.waived),
        });
        if with_sets {
            verdict["sets"] = if self.not_knowable {
                Value::Null
            } else {
                self.sets.0.clone()
            };
        }
        verdict
    }
}

/// The verdict of a commit nothing is known about.
fn unknown_verdict() -> Value {
    serde_json::json!({
        "state": "not_knowable", "required": null, "met": null, "waived": null
    })
}

/// The verdict that a release of the commit would get if the ledger received it on `day`, today,
/// with the next change of the requirements and the state on that day, or without a repository the
/// verdict that says nothing.
pub(crate) async fn commit_verdict(
    pool: &PgPool,
    repository: Option<i64>,
    commit: &str,
    day: chrono::NaiveDate,
    visible: Visibility,
) -> Result<Value, sqlx::Error> {
    let row = match repository {
        Some(repository) => {
            verdict_rows(pool, &[repository], &[commit.to_owned()], &[day], visible)
                .await?
                .pop()
        }
        None => None,
    };
    let next = match (repository, &row) {
        (Some(repository), Some(row)) if !row.not_knowable => {
            next_verdict(pool, repository, commit, visible).await?
        }
        _ => Value::Null,
    };
    let mut verdict = row.map_or_else(
        || {
            let mut verdict = unknown_verdict();
            verdict["sets"] = Value::Null;
            verdict
        },
        |row| row.verdict(true),
    );
    verdict["day"] = day.to_string().into();
    verdict["next"] = next;
    Ok(verdict)
}

/// The next day on which the requirements of the repository change, with its changes and the state
/// of the verdict of the commit then, or null without one.
async fn next_verdict(
    pool: &PgPool,
    repository: i64,
    commit: &str,
    visible: Visibility,
) -> Result<Value, sqlx::Error> {
    let Some((date, changes)) = policy_changes::next(pool, repository).await? else {
        return Ok(Value::Null);
    };
    let commits = [(repository, commit.to_owned(), date)];
    let verdicts = verdicts(pool, &commits, false, visible).await?;
    Ok(verdicts.first().map_or(Value::Null, |verdict| {
        serde_json::json!({ "date": date, "state": verdict["state"], "changes": changes })
    }))
}

/// The verdict of each `(repository, commit, day)`, evaluated for all of them together.
async fn verdict_rows(
    executor: impl PgExecutor<'_>,
    repositories: &[i64],
    commits: &[String],
    days: &[chrono::NaiveDate],
    visible: Visibility,
) -> Result<Vec<VerdictRow>, sqlx::Error> {
    sqlx::query_as(RELEASE_VERDICTS)
        .bind(repositories)
        .bind(commits)
        .bind(days)
        .bind(visible.viewer)
        .bind(visible.max_age_seconds)
        .fetch_all(executor)
        .await
}

/// The verdict of each `(repository, commit, day)` in order, evaluating each repository and day
/// once, with the list of the required Rule Sets behind it when `with_sets`.
pub(crate) async fn verdicts(
    executor: impl PgExecutor<'_>,
    commits: &[(i64, String, chrono::NaiveDate)],
    with_sets: bool,
    visible: Visibility,
) -> Result<Vec<Value>, sqlx::Error> {
    let repositories: Vec<i64> = commits.iter().map(|commit| commit.0).collect();
    let shas: Vec<String> = commits.iter().map(|commit| commit.1.clone()).collect();
    let days: Vec<chrono::NaiveDate> = commits.iter().map(|commit| commit.2).collect();
    let rows = verdict_rows(executor, &repositories, &shas, &days, visible).await?;
    let rows: HashMap<(i64, &str, chrono::NaiveDate), &VerdictRow> = rows
        .iter()
        .map(|row| ((row.repository_id, row.commit_sha.as_str(), row.day), row))
        .collect();
    Ok(commits
        .iter()
        .map(|(repository, commit, day)| {
            rows.get(&(*repository, commit.as_str(), *day))
                .map_or_else(unknown_verdict, |row| row.verdict(with_sets))
        })
        .collect())
}

/// States the verdict of every given release, evaluating each repository and day once, with the
/// list of the required Rule Sets behind it when `with_sets`.
pub(crate) async fn add_release_verdicts<'a>(
    pool: &PgPool,
    releases: impl IntoIterator<Item = &'a mut Release>,
    with_sets: bool,
    visible: Visibility,
) -> Result<(), sqlx::Error> {
    let mut releases: Vec<&mut Release> = releases.into_iter().collect();
    let commits: Vec<_> = releases
        .iter()
        .map(|release| (release.repository_id, release.commit.clone(), release.day))
        .collect();
    let verdicts = verdicts(pool, &commits, with_sets, visible).await?;
    for (release, verdict) in releases.iter_mut().zip(verdicts) {
        release.verdict = Some(verdict);
    }
    Ok(())
}

#[derive(Serialize, FromRow)]
pub(crate) struct ReleaseSummary {
    #[serde(flatten)]
    #[sqlx(flatten)]
    release: Release,
    evidence: Option<Json<Value>>,
}

/// States the verdict of every release of a page, evaluating each repository and day once.
pub(crate) async fn add_summary_verdicts(
    pool: &PgPool,
    summaries: &mut [ReleaseSummary],
    visible: Visibility,
) -> Result<(), sqlx::Error> {
    add_release_verdicts(
        pool,
        summaries.iter_mut().map(|summary| &mut summary.release),
        false,
        visible,
    )
    .await
}

#[derive(Serialize)]
pub(crate) struct ReleaseDetail {
    #[serde(flatten)]
    release: Release,
    evidence: Option<CommitEvidence>,
}

pub(crate) async fn release_detail(
    pool: &PgPool,
    repository: &str,
    version: &str,
    visible: Visibility,
) -> Result<Option<ReleaseDetail>, sqlx::Error> {
    let release: Option<Release> = sqlx::query_as(concat!(
        r#"select repository_id, r.name as repository, version, commit_sha as commit, sender, auth_method,
                  to_char(received_at at time zone 'utc', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') as received_at,
                  received_at::date as day
           from release_facts join repositories as r on r.id = repository_id
           where repository_id = (select repository_id from repository_names where name = $1)
             and version = $2 and repository_id in ("#,
        named_repositories_sql!("$3", "$4", "true"),
        r#")"#
    ))
    .bind(repository)
    .bind(version)
    .bind(visible.viewer)
    .bind(visible.max_age_seconds)
    .fetch_optional(pool)
    .await?;
    let Some(release) = release else {
        return Ok(None);
    };
    let mut release = release;
    add_release_verdicts(pool, [&mut release], true, visible).await?;
    let evidence = commit_evidence(pool, release.repository_id, &release.commit).await?;
    Ok(Some(ReleaseDetail { release, evidence }))
}

// Both paged reads summarize the same selected attestation (`a`).
macro_rules! evidence_summary_sql {
    () => {
        concat!(
            "case when a.id is not null then json_build_object(
             'overall', a.overall,
             'completed_rule_sets', coalesce((
                 select json_agg(json_build_object(
                     'source', source, 'path', path, 'id', id, 'version', version, 'name', name
                 ) order by source, path, id, ",
            version_key!("version"),
            ")
                 from compliance where attestation_id = a.id and complete
             ), '[]'::json)
         ) end as evidence"
        )
    };
}

// The release that a cursor names among those the viewer may read and the filter selects. A deleted
// repository can share its name with the one that took it. The older release of the two then
// continues the page, so that none is read twice.
macro_rules! release_cursor_sql {
    ($name:literal, $version:literal, $filter:literal, $viewer:literal, $max_age:literal) => {
        concat!(
            "select f.received_at, n.name, f.version
             from release_facts as f join repositories as n on n.id = f.repository_id
             where f.version = ",
            $version,
            "
               and (n.name = ",
            $name,
            " or f.repository_id = (
                       select repository_id from repository_names where name = ",
            $name,
            "))
               and (cardinality(",
            $filter,
            "::text[]) = 0 or f.repository_id in (
                       select repository_id from repository_names where name = any(",
            $filter,
            ")))
               and f.repository_id in (",
            named_repositories_sql!($viewer, $max_age, "true"),
            ")
             order by f.received_at limit 1"
        )
    };
}

macro_rules! release_page_query {
    ($candidates:expr) => {
        commit_evidence_query!(
            concat!(
                "candidates as (", $candidates, "),
                 page as (
                     select * from candidates r
                     where ($2::text is null or (r.received_at, r.repository, r.version) < (
                         ", release_cursor_sql!("$2", "$3", "$1", "$8", "$9"), "
                     ))
                     and (cardinality($5::text[]) = 0 or r.sender = any($5))
                     and ($7::jsonb is null or exists (
                         select 1 from jsonb_array_elements($7) as search(terms)
                         where not exists (
                             select 1 from jsonb_array_elements_text(search.terms) as search_term(term)
                             where strpos(r.repository, lower(term)) = 0
                               and strpos(lower(r.version), lower(term)) = 0
                               and strpos(lower(r.sender), lower(term)) = 0
                         )
                     ))
                     and case when cardinality($6::text[]) = 0 then true
                         else coalesce((", latest_commit_check_sql!("overall", "r.repository_id, r.commit_sha"),
                         "), 'none') = any($6) end
                     order by r.received_at desc, r.repository desc, r.version desc
                     limit $4
                 ), evidence_keys as (select distinct repository_id, commit_sha from page), "
            ),
            concat!(r#"select r.repository_id, r.repository, r.version, r.commit_sha as commit, r.sender, r.auth_method,
                      to_char(r.received_at at time zone 'utc', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') as received_at,
                      r.received_at::date as day,
                      "#, evidence_summary_sql!(),
                " from page r left join latest_check a using (repository_id, commit_sha)
                  order by r.received_at desc, r.repository desc, r.version desc"
            )
        )
    };
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReleaseList {
    History,
    Latest,
}

#[derive(Default)]
pub(crate) struct ReleaseFilters {
    pub repositories: Vec<RepositoryIdentity>,
    pub senders: Vec<String>,
    pub evidence: Vec<String>,
    pub search_terms: Vec<Vec<String>>,
}

pub(crate) async fn release_page(
    pool: &PgPool,
    list: ReleaseList,
    before: Option<(&str, &str)>,
    limit: i64,
    filters: &ReleaseFilters,
    visible: Visibility,
) -> Result<Option<Vec<ReleaseSummary>>, sqlx::Error> {
    if let Some((repository, version)) = before {
        let exists: bool = sqlx::query_scalar(concat!(
            "select exists(",
            release_cursor_sql!("$1", "$2", "$5", "$3", "$4"),
            ")"
        ))
        .bind(repository)
        .bind(version)
        .bind(visible.viewer)
        .bind(visible.max_age_seconds)
        .bind(&filters.repositories)
        .fetch_one(pool)
        .await?;
        if !exists {
            return Ok(None);
        }
    }
    let query = match list {
        ReleaseList::History => {
            release_page_query!(concat!(
                "select f.repository_id, n.name as repository, f.version, f.commit_sha, f.sender,
                        f.auth_method, f.received_at
                 from release_facts as f join repositories as n on n.id = f.repository_id
                 where f.repository_id = (select repository_id from repository_names
                                          where name = ($1::text[])[1])
                   and f.repository_id in (",
                named_repositories_sql!("$8", "$9", "true"),
                ")"
            ))
        }
        ReleaseList::Latest => release_page_query!(concat!(
            "select f.repository_id, n.name as repository, f.version, f.commit_sha, f.sender,
                    f.auth_method, f.received_at
             from repository_current_releases as c
             join release_facts as f using (repository_id, version)
             join repositories as n on n.id = f.repository_id
             where (cardinality($1::text[]) = 0 or f.repository_id in (
                       select repository_id from repository_names where name = any($1)))
               and f.repository_id in (",
            named_repositories_sql!("$8", "$9", "cardinality($1::text[]) > 0"),
            ")"
        )),
    };
    let page = sqlx::query_as(query)
        .bind(&filters.repositories)
        .bind(before.map(|(repository, _)| repository))
        .bind(before.map(|(_, version)| version))
        .bind(limit)
        .bind(&filters.senders)
        .bind(&filters.evidence)
        .bind((!filters.search_terms.is_empty()).then_some(Json(&filters.search_terms)))
        .bind(visible.viewer)
        .bind(visible.max_age_seconds);
    if filters.evidence.is_empty() {
        return page.fetch_all(pool).await.map(Some);
    }

    // A sparse evidence filter may inspect the entire remaining history.
    let mut transaction = pool.begin().await?;
    sqlx::query("set local statement_timeout = '2s'")
        .execute(&mut *transaction)
        .await?;
    let releases = page.fetch_all(&mut *transaction).await?;
    transaction.commit().await?;
    Ok(Some(releases))
}

#[derive(Serialize, FromRow)]
pub(crate) struct Deployment {
    id: String,
    target: Json<Value>,
    #[serde(skip)]
    repository_id: i64,
    repository: String,
    version: Option<String>,
    reported_commit: Option<String>,
    commit: Option<String>,
    received_at: String,
    #[serde(skip)]
    day: chrono::NaiveDate,
    sender: String,
    auth_method: String,
    #[sqlx(skip)]
    #[serde(skip_serializing_if = "Option::is_none")]
    verdict: Option<Value>,
}

/// States the verdict of the commit of every given deployment on the day the ledger received it,
/// evaluating each repository and day once.
pub(crate) async fn add_deployment_verdicts<'a>(
    pool: &PgPool,
    deployments: impl IntoIterator<Item = &'a mut Deployment>,
    visible: Visibility,
) -> Result<(), sqlx::Error> {
    let (known, unknown): (Vec<_>, Vec<_>) = deployments
        .into_iter()
        .partition(|deployment| deployment.commit.is_some());
    let commits: Vec<_> = known
        .iter()
        .filter_map(|deployment| {
            let commit = deployment.commit.clone()?;
            Some((deployment.repository_id, commit, deployment.day))
        })
        .collect();
    let verdicts = verdicts(pool, &commits, false, visible).await?;
    for (deployment, verdict) in known.into_iter().zip(verdicts) {
        deployment.verdict = Some(verdict);
    }
    for deployment in unknown {
        deployment.verdict = Some(unknown_verdict());
    }
    Ok(())
}

#[derive(Serialize, FromRow)]
pub(crate) struct DeploymentSummary {
    #[serde(flatten)]
    #[sqlx(flatten)]
    pub deployment: Deployment,
    state: String,
    evidence: Option<Json<Value>>,
}

pub(crate) async fn deployment_page(
    pool: &PgPool,
    repository: Option<&str>,
    before: Option<i64>,
    limit: i64,
    visible: Visibility,
) -> Result<Option<Vec<DeploymentSummary>>, sqlx::Error> {
    if let Some(id) = before {
        let exists: bool = sqlx::query_scalar(concat!(
            "select exists(select from deployment_events
             where id = $1 and ($2::text is null or repository_id = (
                       select repository_id from repository_names where name = $2))
               and repository_id in (",
            named_repositories_sql!("$3", "$4", "$2::text is not null"),
            "))"
        ))
        .bind(id)
        .bind(repository)
        .bind(visible.viewer)
        .bind(visible.max_age_seconds)
        .fetch_one(pool)
        .await?;
        if !exists {
            return Ok(None);
        }
    }

    // Select current events before the cursor, and resolve only the requested page.
    sqlx::query_as(commit_evidence_query!(
        concat!("current_events as (
             select c.deployment_event_id as id, c.sender, c.target_name, c.repository_id,
                    c.version, c.commit_sha, e.auth_method, c.received_at
             from repository_current_deployments c
             join deployment_events e on e.id = c.deployment_event_id
             where ($1::text is null or c.repository_id = (
                       select repository_id from repository_names where name = $1))
               and c.repository_id in (",
             named_repositories_sql!("$4", "$5", "$1::text is not null"),
             ")
         ), page as (
             select * from current_events
             where ($2::bigint is null or (received_at, id) < (
                 select received_at, id from deployment_events where id = $2
             ))
             order by received_at desc, id desc limit $3
         ), resolved as (
             select p.id, p.sender, p.target_name, p.repository_id, p.version, p.received_at,
                    p.auth_method, p.commit_sha as reported_commit,
                    coalesce(p.commit_sha, r.commit_sha) as commit_sha
             from page p left join release_facts r using (repository_id, version)
         ), evidence_keys as (
             select distinct repository_id, commit_sha from resolved where commit_sha is not null
         ), "),
        concat!(
            r#"select d.id::text as id, json_build_object('owner', d.sender, 'name', d.target_name) as target,
                      d.repository_id, n.name as repository, d.version, d.reported_commit, d.commit_sha as commit,
                      to_char(d.received_at at time zone 'utc', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') as received_at,
                      d.received_at::date as day, d.sender, d.auth_method,
                      case when d.commit_sha is null then 'release_not_recorded'
                           when a.id is null then 'no_evidence'
                           else 'evidence' end as state,
                      "#,
            evidence_summary_sql!(),
            " from resolved d join repositories n on n.id = d.repository_id left join latest_check a using (repository_id, commit_sha)
              order by d.received_at desc, d.id desc"
        )
    ))
    .bind(repository)
    .bind(before)
    .bind(limit)
    .bind(visible.viewer)
    .bind(visible.max_age_seconds)
    .fetch_all(pool)
    .await
    .map(Some)
}

#[derive(Serialize, FromRow)]
pub struct Summary {
    id: String,
    received_at: String,
    sender: String,
    repository: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    commit: Option<String>,
    #[sqlx(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    linked_commit: Option<String>,
    #[sqlx(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<String>,
    #[sqlx(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    context: Option<String>,
    #[sqlx(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    auth_method: Option<Json<Value>>,
    #[sqlx(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    execution_point: Option<String>,
    execution_points: Vec<String>,
    overall: String,
    warn_count: i64,
    not_run_count: i64,
    result_count: i64,
}

#[derive(Serialize)]
pub struct ResultRow {
    id: String,
    kind: String,
    status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rule: Option<ResultRule>,
    verification: Verification,
}

#[derive(Serialize)]
struct ResultRule {
    source: String,
    path: String,
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<String>,
}

#[derive(Serialize)]
#[serde(tag = "status", content = "reason", rename_all = "snake_case")]
enum Verification {
    Verified,
    Unverified(UnverifiedReason),
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum UnverifiedReason {
    Unregistered,
    Mismatch,
}

#[derive(Serialize)]
pub struct StoredAttestation {
    #[serde(flatten)]
    summary: Summary,
    ci_run_url: Option<String>,
    rule_sets: Value,
    results: Vec<ResultRow>,
}

#[derive(Serialize)]
pub(crate) struct CommitAttestation {
    #[serde(flatten)]
    summary: Summary,
    results: Vec<ResultRow>,
}

macro_rules! summary_query {
    ($source:expr $(, $extra_column:expr)*) => {
        concat!(
            "select a.id::text as id, \
             to_char(a.received_at at time zone 'utc', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') as received_at, \
             a.sender, (select name from repositories where id = a.repository_id) as repository, \
             a.commit_sha as \"commit\", a.execution_points, a.overall, \
             (select count(*) from attestation_results r \
              where r.attestation_id = a.id and r.status = 'WARN') as warn_count, \
             (select count(*) from attestation_results r \
              where r.attestation_id = a.id and r.status = 'NOT_RUN') as not_run_count, \
             (select count(*) from attestation_results r \
              where r.attestation_id = a.id) as result_count",
            $($extra_column,)*
            " from ",
            $source
        )
    };
}

/// The authentication method stored with the attestation, JSON `null` when it carries none.
macro_rules! auth_method_column {
    () => {
        ", coalesce(a.document->'auth_method', 'null'::jsonb) as auth_method"
    };
}

macro_rules! linked_commit_column {
    () => {
        ", (select l.commit_sha from commit_links l
            where l.run_id = a.run_id and l.repository_id = a.repository_id and l.sender = a.sender
            order by l.id desc limit 1) as linked_commit"
    };
}

pub async fn latest_attestations(
    pool: &PgPool,
    visible: Visibility,
) -> Result<Vec<Summary>, sqlx::Error> {
    sqlx::query_as(summary_query!(
        concat!(
            "(select attestation_id as id, received_at, sender, repository_id, commit_sha, \
                     execution_points, overall, context \
              from repository_current_attestations where repository_id in (",
            visible_repositories_sql!("$1", "$2"),
            ")) a \
             order by repository, a.execution_points, a.context nulls first"
        ),
        ", a.context"
    ))
    .bind(visible.viewer)
    .bind(visible.max_age_seconds)
    .fetch_all(pool)
    .await
}

macro_rules! newest_by_point_winners {
    () => {
        concat!(
            "select distinct on (a.context, p.point) a.id, p.point \
         from attestations a \
         cross join lateral unnest(case when cardinality(a.execution_points) = 0 \
             then array[null::text] else a.execution_points end) as p(point) \
         where a.repository_id = (select repository_id from repository_names where name = $1) \
           and a.repository_id in (",
            named_repositories_sql!("$2", "$3", "true"),
            ") \
         order by a.context nulls first, p.point nulls first, a.received_at desc, a.id desc"
        )
    };
}

/// The identifier of the newest attestation per context and execution point, selected from the
/// columns of the index alone, so that only the winners are read from the table.
pub const NEWEST_BY_POINT_WINNERS: &str = newest_by_point_winners!();

pub async fn newest_per_execution_point(
    pool: &PgPool,
    repository: &str,
    visible: Visibility,
) -> Result<Vec<Summary>, sqlx::Error> {
    sqlx::query_as(summary_query!(
        concat!(
            "(select b.*, w.point as execution_point from (",
            newest_by_point_winners!(),
            ") w join attestations b on b.id = w.id) a \
             order by a.execution_point nulls first, a.context nulls first"
        ),
        ", a.agent, a.context, a.execution_point"
    ))
    .bind(repository)
    .bind(visible.viewer)
    .bind(visible.max_age_seconds)
    .fetch_all(pool)
    .await
}

#[derive(Default)]
pub(crate) struct HistoryFilters {
    pub repository: Option<String>,
    pub senders: Vec<String>,
    pub overall: Vec<String>,
    pub execution_points: Vec<String>,
    pub contexts: Vec<String>,
    pub search_terms: Vec<Vec<String>>,
    pub rule: Option<RuleResultFilter>,
    /// The platform, host and owner whose repositories match.
    pub organization: Option<(String, String, String)>,
    /// Only the viewer's own repositories match, as for the `mine` selection of the reports.
    pub mine: bool,
    /// The first and last day on which a matching attestation was received.
    pub period: Option<(chrono::NaiveDate, chrono::NaiveDate)>,
}

/// A rule identity, keyed as the rule result aggregates key it, and optionally a version of it and
/// the status of its result.
pub(crate) struct RuleResultFilter {
    pub source: String,
    pub path: String,
    pub id: String,
    pub version: Option<String>,
    pub status: Option<String>,
}

/// The attestations of the history read that match its filters and lie before the cursor $1, with
/// the parameters that `bind_history` binds. The rule filter is a scalar subquery with `limit 1`
/// rather than `exists`: PostgreSQL turns an `exists` into a hashed subplan over every stored
/// result, while the page needs only the results of the attestations it walks through.
macro_rules! history_attestations {
    () => {
        concat!(
            "select * from attestations where ($1::uuid is null or id < $1) \
          and ($2::text is null or repository_id = ( \
              select repository_id from repository_names where name = $2)) \
          and repository_id in (",
            named_repositories_sql!("$8", "$9", "$2::text is not null"),
            ") \
          and (cardinality($3::text[]) = 0 or sender = any($3)) \
          and (cardinality($4::text[]) = 0 or overall = any($4)) \
          and (cardinality($5::text[]) = 0 or execution_points && $5) \
          and (cardinality($7::text[]) = 0 or context = any($7)) \
          and ($6::jsonb is null or exists ( \
              select 1 from jsonb_array_elements($6) as search(terms) \
              where not exists ( \
                  select 1 from jsonb_array_elements_text(search.terms) as search_term(term) \
                  where strpos((select name from repositories where id = repository_id), \
                               lower(term)) = 0 \
                    and strpos(lower(sender), lower(term)) = 0 \
              ) \
          )) \
          and ($10::text is null or ( \
              select true from attestation_results as r \
              where r.attestation_id = attestations.id \
                and coalesce(r.rule_source, '') = $10 and coalesce(r.rule_path, '') = $11 \
                and coalesce(r.rule_local_id, r.rule_id) = $12 \
                and ($13::text is null or coalesce(r.rule_version, '') = $13) \
                and ($14::text is null or r.status = $14) \
              limit 1 \
          )) \
          and ($15::text is null or repository_id in ( \
              select repository_id from repository_inventory \
              where (platform, host, owner) = ($15, $16, $17))) \
          and (not $18::boolean or repository_id in (",
            pushable_repositories_sql!("$8", "$9"),
            ")) \
          and ($19::date is null or ( \
              received_at >= ($19::date - interval '1 microsecond')::timestamptz \
                             + interval '1 microsecond' \
              and received_at < ($20::date + 1 - interval '1 microsecond')::timestamptz \
                            + interval '1 microsecond'))"
        )
    };
}

/// Binds the cursor and the filters of `history_attestations!`.
fn bind_history<'q, O>(
    query: sqlx::query::QueryAs<'q, sqlx::Postgres, O, sqlx::postgres::PgArguments>,
    before: Option<Uuid>,
    filters: &'q HistoryFilters,
    visible: Visibility,
) -> sqlx::query::QueryAs<'q, sqlx::Postgres, O, sqlx::postgres::PgArguments> {
    let organization = filters.organization.as_ref();
    query
        .bind(before)
        .bind(filters.repository.as_deref())
        .bind(&filters.senders)
        .bind(&filters.overall)
        .bind(&filters.execution_points)
        .bind((!filters.search_terms.is_empty()).then_some(Json(&filters.search_terms)))
        .bind(&filters.contexts)
        .bind(visible.viewer)
        .bind(visible.max_age_seconds)
        .bind(filters.rule.as_ref().map(|rule| &rule.source))
        .bind(filters.rule.as_ref().map(|rule| &rule.path))
        .bind(filters.rule.as_ref().map(|rule| &rule.id))
        .bind(filters.rule.as_ref().and_then(|rule| rule.version.as_ref()))
        .bind(filters.rule.as_ref().and_then(|rule| rule.status.as_ref()))
        .bind(organization.map(|(platform, _, _)| platform))
        .bind(organization.map(|(_, host, _)| host))
        .bind(organization.map(|(_, _, owner)| owner))
        .bind(filters.mine)
        .bind(filters.period.map(|(first, _)| first))
        .bind(filters.period.map(|(_, last)| last))
}

pub(crate) async fn attestation_history(
    pool: &PgPool,
    before: Option<Uuid>,
    limit: i64,
    filters: &HistoryFilters,
    visible: Visibility,
) -> Result<Vec<Summary>, sqlx::Error> {
    bind_history(
        sqlx::query_as(summary_query!(
            concat!(
                "(",
                history_attestations!(),
                " order by id desc limit $21) a order by a.id desc"
            ),
            ", a.agent, a.context",
            auth_method_column!(),
            linked_commit_column!()
        )),
        before,
        filters,
        visible,
    )
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// The number of attestations that every page of the history read returns for the filters.
pub(crate) async fn attestation_count(
    pool: &PgPool,
    filters: &HistoryFilters,
    visible: Visibility,
) -> Result<i64, sqlx::Error> {
    let (total,): (i64,) = bind_history(
        sqlx::query_as(concat!(
            "select count(*) from (",
            history_attestations!(),
            ") as matched"
        )),
        None,
        filters,
        visible,
    )
    .fetch_one(pool)
    .await?;
    Ok(total)
}

pub(crate) async fn commit_attestations(
    pool: &PgPool,
    repository: i64,
    commit: &str,
) -> Result<Vec<CommitAttestation>, sqlx::Error> {
    let rows = sqlx::query(summary_query!(
        concat!(
            "(select * from (select a.*",
            linked_commit_column!(),
            " from attestations a where a.id in (
                  select reported.id from attestations reported
                  where reported.repository_id = $1 and reported.commit_sha = $2
                  union
                  select linked.id from commit_links l
                  join attestations linked on linked.run_id = l.run_id
                   and linked.repository_id = l.repository_id and linked.sender = l.sender
                  where l.repository_id = $1 and l.commit_sha = $2)) resolved
              where commit_sha = $2 or linked_commit = $2
              order by id desc limit 100) a order by a.id desc"
        ),
        ", a.agent, a.context, a.linked_commit, a.id as attestation_id",
        auth_method_column!()
    ))
    .bind(repository)
    .bind(commit)
    .fetch_all(pool)
    .await?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let ids = rows
        .iter()
        .map(|row| row.try_get("attestation_id"))
        .collect::<Result<Vec<Uuid>, _>>()?;
    let mut results = attestation_results(pool, &ids).await?;
    rows.iter()
        .zip(ids)
        .map(|(row, id)| {
            Ok(CommitAttestation {
                summary: Summary::from_row(row)?,
                results: results.remove(&id).unwrap_or_default(),
            })
        })
        .collect()
}

/// The newest three push records that contain a commit, newest first by receipt time, as the
/// JSON array of the push records read (CON-0040).
pub(crate) async fn commit_pushes(
    pool: &PgPool,
    repository: i64,
    commit: &str,
) -> Result<Value, sqlx::Error> {
    sqlx::query_scalar(
        "with matched as (
             select p.id, p.received_at, p.sender, p.truncated, p.run_id, p.repository_id
             from pushes p
             where p.id in (select c.push_id from push_commits c
                            where c.repository_id = $1 and c.commit_sha = $2)
             order by p.received_at desc, p.id desc limit 3
         )
         select coalesce(jsonb_agg(jsonb_build_object(
             'received_at', to_char(m.received_at at time zone 'utc', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
             'sender', m.sender,
             'truncated', m.truncated,
             'pre_push', (
                 select jsonb_build_object('id', a.id::text,
                                           'execution_points', a.execution_points,
                                           'overall', a.overall)
                 from attestations a
                 where a.run_id = m.run_id and a.repository_id = m.repository_id and a.sender = m.sender
                 order by a.id desc limit 1),
             'ref_updates', (
                 select jsonb_agg(jsonb_build_object(
                     'ref', u.ref_name, 'old', u.old_sha, 'new', u.new_sha,
                     'check', (
                         select jsonb_build_object('id', a.id::text, 'overall', a.overall)
                         from attestations a
                         where a.repository_id = m.repository_id and a.commit_sha = u.new_sha
                           and 'check' = any(a.execution_points)
                         order by a.received_at desc, a.id desc limit 1)
                 ) order by u.position)
                 from push_ref_updates u where u.push_id = m.id),
             'commits', (
                 select jsonb_agg(jsonb_build_object(
                     'commit', c.commit_sha,
                     'runs', coalesce((
                         select jsonb_agg(jsonb_build_object(
                             'execution_point', runs.point, 'count', runs.total,
                             'not_passed', runs.not_passed
                         ) order by runs.point)
                         from (
                             select point, count(*) as total,
                                    count(*) filter (where a.overall <> 'PASS') as not_passed
                             from commit_links l
                             join attestations a on a.run_id = l.run_id
                              and a.repository_id = l.repository_id and a.sender = l.sender
                             cross join unnest(a.execution_points) as points(point)
                             where l.push_id = m.id and l.commit_sha = c.commit_sha
                               and l.id = (select max(newest.id) from commit_links newest
                                           where newest.run_id = a.run_id
                                             and newest.repository_id = a.repository_id
                                             and newest.sender = a.sender)
                             group by point
                         ) runs
                     ), '[]'::jsonb)
                 ) order by c.position)
                 from push_commits c where c.push_id = m.id)
         ) order by m.received_at desc, m.id desc), '[]'::jsonb)
         from matched m",
    )
    .bind(repository)
    .bind(commit)
    .fetch_one(pool)
    .await
}

pub async fn attestation(
    pool: &PgPool,
    id: Uuid,
    visible: Visibility,
) -> Result<Option<StoredAttestation>, sqlx::Error> {
    let attestation = sqlx::query(summary_query!(
        concat!(
            "attestations a where a.id = $1 and a.repository_id in (",
            named_repositories_sql!("$2", "$3", "true"),
            ")"
        ),
        linked_commit_column!(),
        auth_method_column!(),
        concat!(
            ", a.agent, a.context, a.ci_run_url, (select coalesce(jsonb_agg(
                case when s.description is null then binding
                     else binding || jsonb_build_object('description', s.description)
                end order by position
            ), '[]'::jsonb)
            from jsonb_array_elements(a.rule_sets) with ordinality as b(binding, position)
            left join rule_set_registrations s
              on s.source = binding->>'source' and s.path = binding->>'path'
             and s.id = binding->>'id' and s.version in (binding->>'version', ",
            alternate_version!("binding->>'version'"),
            ")) as rule_sets"
        )
    ))
    .bind(id)
    .bind(visible.viewer)
    .bind(visible.max_age_seconds)
    .fetch_optional(pool)
    .await?;
    let Some(attestation) = attestation else {
        return Ok(None);
    };
    let summary = Summary::from_row(&attestation)?;
    let rule_sets = attestation.try_get("rule_sets")?;
    let ci_run_url = attestation.try_get("ci_run_url")?;
    let mut results = attestation_results(pool, &[id]).await?;
    Ok(Some(StoredAttestation {
        summary,
        ci_run_url,
        rule_sets,
        results: results.remove(&id).unwrap_or_default(),
    }))
}

async fn attestation_results(
    pool: &PgPool,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, Vec<ResultRow>>, sqlx::Error> {
    let rows = sqlx::query_as(concat!(
        "select r.attestation_id, r.rule_id, r.kind, r.status, registration.name, registration.description, \
", unverified_reason!(), ", \
                r.rule_source, r.rule_path, r.rule_local_id, r.rule_version \
         from attestation_results r ", join_result_registration!(), " \
         where r.attestation_id = any($1) order by r.attestation_id, r.position",
    ))
    .bind(ids)
    .fetch_all(pool)
    .await?;
    let mut results = HashMap::<_, Vec<_>>::new();
    for (
        attestation_id,
        id,
        kind,
        status,
        name,
        description,
        unverified_reason,
        source,
        path,
        local_id,
        version,
    ) in rows
    {
        results.entry(attestation_id).or_default().push(ResultRow {
            id,
            kind,
            status,
            name,
            description,
            rule: match (source, path, local_id) {
                (Some(source), Some(path), Some(id)) => Some(ResultRule {
                    source,
                    path,
                    id,
                    version,
                }),
                _ => None,
            },
            verification: match unverified_reason {
                None::<String> => Verification::Verified,
                Some(reason) if reason == "mismatch" => {
                    Verification::Unverified(UnverifiedReason::Mismatch)
                }
                Some(_) => Verification::Unverified(UnverifiedReason::Unregistered),
            },
        });
    }
    Ok(results)
}
