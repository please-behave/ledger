use ledger::database;
use sqlx::PgPool;

/// Rebuilds the current state of the facts from their history, for tests and the benchmark that
/// write or rewrite the history directly instead of through ingest.
pub async fn rebuild_current_state(pool: &PgPool) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(
        "truncate repository_current_attestations, repository_current_releases,
                  repository_current_deployments, repository_current_heads,
                  repository_current_evidenced_heads, repository_current_observation_gaps,
                  repository_current_rule_set_completeness;
         insert into repository_current_attestations
             (repository, execution_points, context, attestation_id, sender, commit_sha, overall, received_at)
         select distinct on (repository, execution_points, coalesce(context, ''))
                repository, execution_points, context, id, sender, commit_sha, overall, received_at
         from attestations
         where commit_sha is not null
         order by repository, execution_points, coalesce(context, ''), received_at desc, id desc;
         insert into repository_current_releases (repository, version, commit_sha, received_at)
         select distinct on (repository) repository, version, commit_sha, received_at
         from release_facts
         order by repository, received_at desc, version desc;
         insert into repository_current_deployments
             (repository, sender, target_name, deployment_event_id, version, commit_sha, received_at)
         select distinct on (repository, sender, target_name)
                repository, sender, target_name, id, version, commit_sha, received_at
         from deployment_events
         order by repository, sender, target_name, received_at desc, id desc;
         insert into repository_current_heads
             (platform, host, owner, name, branch, commit_sha, committed_at, observed_at)
         select distinct on (platform, host, owner, name)
                platform, host, owner, name, branch, commit_sha, committed_at, observed_at
         from repository_head_observations
         order by platform, host, owner, name, observed_at desc, branch desc, commit_sha desc;
         insert into repository_current_evidenced_heads
             (platform, host, owner, name, branch, commit_sha, observed_at)
         select distinct on (platform, host, owner, name)
                platform, host, owner, name, branch, commit_sha, observed_at
         from repository_head_observations as observed
         where exists (
             select 1 from attestations a
             where a.repository = observed.repository
               and a.commit_sha = observed.commit_sha
               and a.execution_points @> array['check'])
         order by platform, host, owner, name, observed_at desc, branch desc, commit_sha desc;
         insert into repository_current_observation_gaps
             (platform, host, owner, name, first_uncovered_at, observed_heads_since_evidence)
         select r.platform, r.host, r.owner, r.name,
                gap.first_uncovered_at, gap.observed_heads_since_evidence
         from (select observed.platform, observed.host, observed.owner, observed.name,
                      evidenced.observed_at, evidenced.branch, evidenced.commit_sha
               from (select distinct platform, host, owner, name
                     from repository_head_observations) as observed
               left join repository_current_evidenced_heads as evidenced
                   on (evidenced.platform, evidenced.host, evidenced.owner, evidenced.name) =
                      (observed.platform, observed.host, observed.owner, observed.name)) as r
         cross join lateral (
             select min(observed.observed_at) as first_uncovered_at,
                    count(*) as observed_heads_since_evidence
             from repository_head_observations as observed
             where (observed.platform, observed.host, observed.owner, observed.name) =
                   (r.platform, r.host, r.owner, r.name)
               and (r.observed_at is null or
                    (observed.observed_at, observed.branch, observed.commit_sha) >
                    (r.observed_at, r.branch, r.commit_sha))
         ) as gap;",
    )
    .execute(pool)
    .await
    ?;
    let repositories: Vec<String> = sqlx::query_scalar(
        "select distinct repository from repository_current_attestations
         where execution_points @> array['check'] order by repository",
    )
    .fetch_all(pool)
    .await?;
    // Each repository of a batch holds its locks until the batch commits.
    for batch in repositories.chunks(50) {
        let mut transaction = pool.begin().await?;
        for repository in batch {
            database::refresh_rule_set_completeness(&mut transaction, repository).await?;
        }
        transaction.commit().await?;
    }
    Ok(())
}
