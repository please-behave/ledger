use sqlx::PgConnection;
use uuid::Uuid;

/// The attestations that resolve to a commit through a link of a push record under the newest-link
/// rule of the commit pushes read (CON-0040), once per distinct, non-empty execution point, with
/// their outcome.
macro_rules! resolved_runs {
    ($filter:literal) => {
        concat!(
            "select l.repository_id, l.commit_sha, point.execution_point, a.overall
             from commit_links l
             join attestations a on a.run_id = l.run_id
              and a.repository_id = l.repository_id and a.sender = l.sender
             cross join lateral (
                 select distinct execution_point
                 from unnest(a.execution_points) as points(execution_point)
                 where execution_point <> ''
             ) point
             where l.push_id is not null
               and l.id = (select max(newest.id) from commit_links newest
                           where newest.run_id = a.run_id
                             and newest.repository_id = a.repository_id
                             and newest.sender = a.sender)
               and ",
            $filter
        )
    };
}

macro_rules! count_runs {
    ($filter:literal) => {
        concat!(
            "insert into commit_summary_runs as counted
                 (repository_id, commit_sha, execution_point, runs, runs_not_passed)
             select repository_id, commit_sha, execution_point, count(*),
                    count(*) filter (where overall <> 'PASS')
             from (",
            resolved_runs!($filter),
            ") resolved
             group by 1, 2, 3
             order by 1, 2, 3"
        )
    };
}

macro_rules! keep_earliest {
    () => {
        " on conflict (repository_id, commit_sha) do update set
             first_push_at = least(summary.first_push_at, excluded.first_push_at),
             first_check_at = least(summary.first_check_at, excluded.first_check_at)"
    };
}

macro_rules! keep_seen_range {
    () => {
        " on conflict (repository_id, rule_set_source, rule_set_path, rule_set_id, version)
          do update set
              first_seen_at = least(seen.first_seen_at, excluded.first_seen_at),
              last_seen_at = greatest(seen.last_seen_at, excluded.last_seen_at)"
    };
}

/// The Rule Set versions that the check attestations bind for `check`, with the time of each.
macro_rules! bound_versions {
    ($filter:literal) => {
        concat!(
            "select a.repository_id, binding->>'source' as rule_set_source,
                    binding->>'path' as rule_set_path, binding->>'id' as rule_set_id,
                    binding->>'version' as version, a.received_at
             from attestations a
             cross join lateral jsonb_array_elements(a.rule_sets) as binding
             where a.execution_points @> array['check'] and binding->'execution_points' ? 'check'
               and ",
            $filter
        )
    };
}

/// Serializes the statements that resolve runs of a repository through their newest link, so that
/// a run attestation and a push or link that resolves it in concurrent transactions count once.
async fn lock(connection: &mut PgConnection, repository: i64) -> Result<(), sqlx::Error> {
    sqlx::query(
        "select pg_advisory_xact_lock(hashtextextended('commit-summaries/' || $1::bigint, 0))",
    )
    .bind(repository)
    .execute(connection)
    .await?;
    Ok(())
}

/// Recounts the runs of every commit that a link of the given runs or the given commits names,
/// so that a run relinked by a newer link moves to its new commit.
async fn recount(
    connection: &mut PgConnection,
    repository: i64,
    sender: &str,
    runs: &[Uuid],
    commits: &[String],
) -> Result<(), sqlx::Error> {
    let affected: Vec<String> = sqlx::query_scalar(
        "select commit_sha from commit_links
         where repository_id = $1 and sender = $2 and run_id = any($3)
         union
         select unnest($4::text[])
         order by 1",
    )
    .bind(repository)
    .bind(sender)
    .bind(runs)
    .bind(commits)
    .fetch_all(&mut *connection)
    .await?;
    sqlx::query(
        "delete from commit_summary_runs where repository_id = $1 and commit_sha = any($2)",
    )
    .bind(repository)
    .bind(&affected)
    .execute(&mut *connection)
    .await?;
    sqlx::query(count_runs!(
        "l.repository_id = $1 and l.commit_sha = any($2)"
    ))
    .bind(repository)
    .bind(&affected)
    .execute(&mut *connection)
    .await?;
    Ok(())
}

/// Records the first push of the commits of a stored push record and recounts their runs and
/// those of the commits its runs were linked to before, in its ingest transaction.
pub(crate) async fn add_push(
    connection: &mut PgConnection,
    push: i64,
    repository: i64,
    sender: &str,
    runs: &[Uuid],
    commits: &[String],
) -> Result<(), sqlx::Error> {
    lock(connection, repository).await?;
    sqlx::query(concat!(
        "insert into commit_summaries as summary (repository_id, commit_sha, first_push_at)
         select distinct c.repository_id, c.commit_sha, p.received_at
         from push_commits c join pushes p on p.id = c.push_id
         where c.push_id = $1
         order by 1, 2",
        keep_earliest!()
    ))
    .bind(push)
    .execute(&mut *connection)
    .await?;
    recount(connection, repository, sender, runs, commits).await
}

/// Recounts the runs of the commits that stored commit links name or named before, in their
/// ingest transaction, since a link newer than a push record's moves a run away from its commit.
pub(crate) async fn add_commit_links(
    connection: &mut PgConnection,
    repository: i64,
    sender: &str,
    runs: &[Uuid],
) -> Result<(), sqlx::Error> {
    lock(connection, repository).await?;
    recount(connection, repository, sender, runs, &[]).await
}

/// Records the first check of the commit and the Rule Set versions a stored check attestation
/// binds, and counts a run attestation for the commit its newest link resolves it to, in its
/// ingest transaction.
pub(crate) async fn add_attestation(
    connection: &mut PgConnection,
    attestation: Uuid,
    repository: i64,
    has_run: bool,
    is_check: bool,
) -> Result<(), sqlx::Error> {
    if has_run {
        lock(connection, repository).await?;
    }
    if is_check {
        sqlx::query(concat!(
            "insert into commit_summaries as summary (repository_id, commit_sha, first_check_at)
             select repository_id, commit_sha, received_at from attestations
             where id = $1 and commit_sha is not null",
            keep_earliest!()
        ))
        .bind(attestation)
        .execute(&mut *connection)
        .await?;
    }
    if has_run {
        sqlx::query(concat!(
            count_runs!("a.id = $1"),
            " on conflict (repository_id, commit_sha, execution_point) do update set
                 runs = counted.runs + excluded.runs,
                 runs_not_passed = counted.runs_not_passed + excluded.runs_not_passed"
        ))
        .bind(attestation)
        .execute(&mut *connection)
        .await?;
    }
    if is_check {
        sqlx::query(concat!(
            "insert into rule_set_versions_seen as seen
                 (repository_id, rule_set_source, rule_set_path, rule_set_id, version, first_seen_at,
                  last_seen_at)
             select distinct repository_id, rule_set_source, rule_set_path, rule_set_id, version,
                    received_at, received_at
             from (",
            bound_versions!("a.id = $1"),
            ") bound
             order by 1, 2, 3, 4, 5",
            keep_seen_range!()
        ))
        .bind(attestation)
        .execute(connection)
        .await?;
    }
    Ok(())
}

/// Derives the commit summaries and Rule Set versions of a batch of repositories from the stored
/// push records, links and attestations, in the backfill transaction of the batch. The first times
/// only move earlier and the runs are recounted, so that nothing counts twice and a rerun changes
/// nothing.
pub(crate) async fn backfill(
    connection: &mut PgConnection,
    repositories: &[i64],
) -> Result<(), sqlx::Error> {
    for &repository in repositories {
        lock(connection, repository).await?;
    }
    sqlx::query(concat!(
        "insert into commit_summaries as summary
             (repository_id, commit_sha, first_push_at, first_check_at)
         select repository_id, commit_sha, min(pushed_at), min(checked_at)
         from (
             select c.repository_id, c.commit_sha, p.received_at as pushed_at,
                    null::timestamptz as checked_at
             from push_commits c join pushes p on p.id = c.push_id
             where c.repository_id = any($1)
             union all
             select repository_id, commit_sha, null, received_at
             from attestations
             where repository_id = any($1) and commit_sha is not null
               and execution_points @> array['check']
         ) times
         group by 1, 2
         order by 1, 2",
        keep_earliest!()
    ))
    .bind(repositories)
    .execute(&mut *connection)
    .await?;
    sqlx::query("delete from commit_summary_runs where repository_id = any($1)")
        .bind(repositories)
        .execute(&mut *connection)
        .await?;
    sqlx::query(count_runs!("l.repository_id = any($1)"))
        .bind(repositories)
        .execute(&mut *connection)
        .await?;
    sqlx::query(concat!(
        "insert into rule_set_versions_seen as seen
             (repository_id, rule_set_source, rule_set_path, rule_set_id, version, first_seen_at,
              last_seen_at)
         select repository_id, rule_set_source, rule_set_path, rule_set_id, version,
                min(received_at), max(received_at)
         from (",
        bound_versions!("a.repository_id = any($1)"),
        ") bound
         group by 1, 2, 3, 4, 5
         order by 1, 2, 3, 4, 5",
        keep_seen_range!()
    ))
    .bind(repositories)
    .execute(connection)
    .await?;
    Ok(())
}
