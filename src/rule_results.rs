use sqlx::PgConnection;
use uuid::Uuid;

/// The results of the selected attestations, once per distinct execution point of their
/// attestation, keyed as the aggregates are: a result without rule metadata under its result ID,
/// unless that ID is empty.
macro_rules! keyed_results {
    ($filter:literal) => {
        concat!(
            "select a.repository_id, a.received_at, coalesce(r.rule_source, '') as rule_source,
                    coalesce(r.rule_path, '') as rule_path,
                    coalesce(r.rule_local_id, r.rule_id) as rule_local_id,
                    coalesce(r.rule_version, '') as rule_version, point.execution_point,
                    r.status, r.duration_ms
             from attestations a
             join attestation_results r on r.attestation_id = a.id
             cross join lateral (
                 select distinct execution_point
                 from unnest(a.execution_points) as points(execution_point)
                 where execution_point <> ''
             ) point
             where coalesce(r.rule_local_id, r.rule_id) <> '' and ",
            $filter
        )
    };
}

/// Adds the rows of `counted` to the daily and total aggregates. Both inserts lock their rows in
/// key order, so that concurrent ingests and backfill batches of one repository cannot deadlock.
macro_rules! add_to_aggregates {
    ($counted:expr) => {
        concat!(
            "with counted as (",
            $counted,
            "), days as (
                 insert into rule_result_days as daily
                     (repository_id, day, rule_source, rule_path, rule_local_id, rule_version,
                      execution_point, runs, pass_count, fail_count, error_count, not_run_count,
                      warn_count, duration_sum_ms, duration_count, duration_max_ms)
                 select repository_id, received_at::date, rule_source, rule_path,
                        rule_local_id, rule_version, execution_point, count(*),
                        count(*) filter (where status = 'PASS'),
                        count(*) filter (where status = 'FAIL'),
                        count(*) filter (where status = 'ERROR'),
                        count(*) filter (where status = 'NOT_RUN'),
                        count(*) filter (where status = 'WARN'),
                        coalesce(sum(duration_ms), 0), count(duration_ms), max(duration_ms)
                 from counted
                 group by 1, 2, 3, 4, 5, 6, 7
                 order by 1, 2, 3, 4, 5, 6, 7
                 on conflict (repository_id, day, rule_source, rule_path, rule_local_id, rule_version,
                              execution_point) do update set
                     runs = daily.runs + excluded.runs,
                     pass_count = daily.pass_count + excluded.pass_count,
                     fail_count = daily.fail_count + excluded.fail_count,
                     error_count = daily.error_count + excluded.error_count,
                     not_run_count = daily.not_run_count + excluded.not_run_count,
                     warn_count = daily.warn_count + excluded.warn_count,
                     duration_sum_ms = daily.duration_sum_ms + excluded.duration_sum_ms,
                     duration_count = daily.duration_count + excluded.duration_count,
                     duration_max_ms = greatest(daily.duration_max_ms, excluded.duration_max_ms)
             )
             insert into rule_result_totals as total
                 (repository_id, rule_source, rule_path, rule_local_id, rule_version, execution_point,
                  first_run_at, last_run_at, last_failure_at, runs, failures)
             select repository_id, rule_source, rule_path, rule_local_id, rule_version, execution_point,
                    min(received_at), max(received_at),
                    max(received_at) filter (where status in ('FAIL', 'ERROR')), count(*),
                    count(*) filter (where status in ('FAIL', 'ERROR'))
             from counted
             group by 1, 2, 3, 4, 5, 6
             order by 1, 2, 3, 4, 5, 6
             on conflict (repository_id, rule_source, rule_path, rule_local_id, rule_version,
                          execution_point) do update set
                 first_run_at = least(total.first_run_at, excluded.first_run_at),
                 last_run_at = greatest(total.last_run_at, excluded.last_run_at),
                 last_failure_at = greatest(total.last_failure_at, excluded.last_failure_at),
                 runs = total.runs + excluded.runs,
                 failures = total.failures + excluded.failures"
        )
    };
}

/// Adds the results of one stored attestation to the aggregates, in its ingest transaction.
pub(crate) async fn add_attestation(
    connection: &mut PgConnection,
    attestation: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(add_to_aggregates!(keyed_results!("a.id = $1")))
        .bind(attestation)
        .execute(connection)
        .await?;
    Ok(())
}

// The first run of a key that ingest aggregated marks where ingest began to count it: the
// backfill adds only results received before it, and afterwards the first run is the earliest
// stored one, so that a second backfill adds nothing.
const BACKFILL_REPOSITORIES_SQL: &str = add_to_aggregates!(concat!(
    "select results.*
     from (",
    keyed_results!("a.repository_id = any($1)"),
    ") results
     left join rule_result_totals total
       using (repository_id, rule_source, rule_path, rule_local_id, rule_version, execution_point)
     where total.first_run_at is null or results.received_at < total.first_run_at"
));

/// Makes the batches of the backfill and a recount of one repository see each other, as each adds
/// only what is not counted yet.
async fn lock(connection: &mut PgConnection, repositories: &[i64]) -> Result<(), sqlx::Error> {
    sqlx::query(
        "select pg_advisory_xact_lock(hashtextextended('rule-results/' || id, 0))
         from unnest($1::bigint[]) as id",
    )
    .bind(repositories)
    .execute(connection)
    .await
    .map(drop)
}

/// Adds the stored results of a batch of repositories, given in order, that ingest has not
/// aggregated to the aggregates, in one statement of the backfill transaction of the batch.
pub(crate) async fn backfill(
    connection: &mut PgConnection,
    repositories: &[i64],
) -> Result<(), sqlx::Error> {
    lock(connection, repositories).await?;
    sqlx::query(BACKFILL_REPOSITORIES_SQL)
        .bind(repositories)
        .execute(connection)
        .await?;
    Ok(())
}

/// Counts the results of a repository again that received the attestations of another one. No
/// attestation of it may arrive meanwhile.
pub(crate) async fn recount(
    connection: &mut PgConnection,
    repository: i64,
) -> Result<(), sqlx::Error> {
    lock(connection, &[repository]).await?;
    for counted in [
        "delete from rule_result_days where repository_id = $1",
        "delete from rule_result_totals where repository_id = $1",
    ] {
        sqlx::query(counted)
            .bind(repository)
            .execute(&mut *connection)
            .await?;
    }
    backfill(connection, &[repository]).await
}
