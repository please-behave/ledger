repositories as (
    -- The position orders the result. It is assigned to the narrow rows, so that the planner has no
    -- reason to keep the order of the identities through the joins, which costs more than hashing.
    select listed.*, r.name as repository,
           row_number() over (order by r.name, listed.platform, listed.repository_id) as position
    from (
        select repository_id, platform, host, owner, name, archived, gone_at, ownership_file
        from repository_inventory
        where (not archived or $1) and (gone_at is null or $10) and repository_id in (select repository_id from visible)
          and ($4::text is null and $8::text is null or repository_id in (select repository_id from filtered))
        union all
        select repository_id, null, null, null, null, false, null, null from unverified
    ) as listed
    join repositories as r on r.id = listed.repository_id
), overview as (
    select r.position, r.repository_id, r.repository, r.platform,
           -- A name that leads to another repository does not tell the two apart.
           exists (
               select from repository_names as named
               where named.name = r.repository and named.repository_id <> r.repository_id
           ) as name_reused,
           r.archived, r.gone_at as deleted_at, r.ownership_file, heartbeat.completed_at,
           latest_check.id as check_id, latest_check.commit as check_commit,
           latest_check.overall as check_overall, latest_check.received_at as check_received_at,
           head.branch as head_branch, head.commit as head_commit,
           head.committed_at as head_committed_at, head.observed_at as head_observed_at,
           policy.outcome as policy_outcome, policy.reasons as policy_reasons,
           policy.unmet_since as policy_unmet_since,
           policy_next.applies_from as policy_next_date, policy_next.outcome as policy_next_outcome,
           policy_next.reasons as policy_next_reasons,
           gap.first_uncovered_at, coalesce(gap.observed_heads_since_evidence, 0) as observed_heads_since_evidence,
           status_interval.outcome as status_outcome, status_interval.step as status_step,
           status_interval.valid_from as status_since,
           release.version as release_version, release.commit as release_commit,
           release.received_at as release_received_at,
           deployment.owner as deployment_owner, deployment.name as deployment_name,
           deployment.received_at as deployment_received_at,
           properties.coverage as properties_coverage,
           coalesce(monitoring.mode, 'full') as monitoring, monitoring.note as monitoring_note,
           monitoring.set_by as monitoring_set_by, monitoring.set_by_name as monitoring_set_by_name,
           monitoring.set_at as monitoring_set_at,
           coalesce(viewer_access.administrator, false) as viewer_administers,
           viewer_access.permission as viewer_permission,
           administered_owner.owner is not null or r.platform is null as viewer_administers_owner
    from repositories r
    left join repository_monitoring monitoring on monitoring.repository_id = r.repository_id
    left join (
        select repository_id, person.permission, person.administrator
        from repository_access as access
        join repository_access_users as person using (repository_id)
        where person.user_id = $2
          and access.read_at >= now() - make_interval(secs => $3)
    ) viewer_access
        on viewer_access.repository_id = r.repository_id
        and r.gone_at is null
    left join (
        select administrators.platform, administrators.host, administrators.owner
        from owner_administrators as administrators
        join owner_administrator_users as person using (platform, host, owner)
        where administrators.coverage = 'known'
          and person.user_id = $2
          and administrators.read_at >= now() - make_interval(secs => $3)
    ) administered_owner
        on (administered_owner.platform, administered_owner.host, administered_owner.owner) = (r.platform, r.host, r.owner)
    left join repository_properties properties
        on properties.repository_id = r.repository_id
    left join lateral (
        select max(completed_at) as completed_at
        from collector_heartbeats
        where platform = r.platform and host = r.host
          and scope in (r.owner || '/*', r.owner || '/' || r.name)
    ) heartbeat on true
    -- The newest row of a repository is the one without a newer one, here and for the policy and
    -- the deployment, and the next policy row is the one without a sooner one: an anti join can
    -- hash a kept table once, where a lateral subquery with a limit probes it for every repository.
    left join (
        select newest.repository_id, newest.attestation_id::text as id, newest.commit_sha as commit,
               newest.overall, newest.received_at
        from repository_current_attestations newest
        where newest.execution_points @> array['check']
          and not exists (
              select 1
              from repository_current_attestations newer
              where newer.repository_id = newest.repository_id
                and newer.execution_points @> array['check']
                and (newer.received_at, newer.attestation_id) > (newest.received_at, newest.attestation_id)
          )
    ) latest_check on latest_check.repository_id = r.repository_id
    left join lateral (
        select branch, commit_sha as commit, committed_at, observed_at
        from repository_current_heads
        where repository_id = r.repository_id
    ) head on true
    left join (
        select newest.repository_id, newest.outcome, newest.reasons, newest.unmet_since
        from repository_policy_summaries newest
        where newest.applies_from <= statement_timestamp()::date
          and not exists (
              select 1
              from repository_policy_summaries newer
              where newer.repository_id = newest.repository_id
                and newer.applies_from > newest.applies_from
                and newer.applies_from <= statement_timestamp()::date
          )
    ) policy on policy.repository_id = r.repository_id
    left join (
        select soonest.repository_id, soonest.applies_from, soonest.outcome, soonest.reasons
        from repository_policy_summaries soonest
        where soonest.applies_from > statement_timestamp()::date
          and not exists (
              select 1
              from repository_policy_summaries sooner
              where sooner.repository_id = soonest.repository_id
                and sooner.applies_from < soonest.applies_from
                and sooner.applies_from > statement_timestamp()::date
          )
    ) policy_next on policy_next.repository_id = r.repository_id
    left join repository_current_observation_gaps gap
        on gap.repository_id = r.repository_id
    -- The status interval in force is the newest one that has begun. The partial index on the
    -- status dimension holds the columns read, so that each repository costs one probe of the index
    -- alone, without a visit to the table.
    left join lateral (
        select i.outcome, i.step, i.valid_from
        from repository_state_intervals i
        where i.repository_id = r.repository_id
          and i.dimension = 'status'
          and i.valid_from <= statement_timestamp()
        order by i.valid_from desc, i.id desc
        limit 1
    ) status_interval on true
    left join lateral (
        select version, commit_sha as commit, received_at
        from repository_current_releases
        where repository_id = r.repository_id
    ) release on true
    left join (
        select newest.repository_id, newest.sender as owner, newest.target_name as name, newest.received_at
        from repository_current_deployments newest
        where not exists (
            select 1
            from repository_current_deployments newer
            where newer.repository_id = newest.repository_id
              and (newer.received_at, newer.deployment_event_id) > (newest.received_at, newest.deployment_event_id)
        )
    ) deployment on deployment.repository_id = r.repository_id
)
-- The columns stay plain: building one JSON document per repository and carrying it through the
-- sort costs more than all lookups together.
select statement_timestamp() as now, overview.*
from overview
order by overview.position
