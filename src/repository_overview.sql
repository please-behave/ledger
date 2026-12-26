repositories as (
    -- The position orders the result. It is assigned to the narrow rows, so that the planner has no
    -- reason to keep the order of the identities through the joins, which costs more than hashing.
    select repository, platform, host, owner, name, archived, gone_at, platform_id, ownership_file,
           row_number() over (order by repository, platform) as position
    from repository_inventory as listed
    where (not archived or $1)
      and (gone_at is null or $10 and not exists (
          select from repository_inventory as present
          where present.gone_at is null
            and (present.platform, present.host, present.platform_id)
                = (listed.platform, listed.host, listed.platform_id)))
      and repository in (select repository from visible)
      and ($4::text is null and $8::text is null or repository in (select repository from filtered))
), overview as (
    select r.position, r.repository, r.platform, r.archived, r.gone_at as deleted_at, former.names as former_names, r.ownership_file, heartbeat.completed_at,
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
           administered_owner.owner is not null as viewer_administers_owner
    from repositories r
    left join (
        select platform, host, platform_id,
               array_agg(repository order by gone_at desc, repository) as names
        from repository_inventory
        where gone_at is not null and platform_id is not null
        group by platform, host, platform_id
    ) former
        on (former.platform, former.host, former.platform_id) = (r.platform, r.host, r.platform_id)
        and r.gone_at is null
    left join repository_monitoring monitoring on monitoring.repository = r.repository
    left join (
        select person.platform, person.host, person.owner, person.name,
               person.permission, person.administrator
        from repository_access as access
        join repository_access_users as person using (platform, host, owner, name)
        where person.user_id = $2
          and access.read_at >= now() - make_interval(secs => $3)
    ) viewer_access
        on (viewer_access.platform, viewer_access.host, viewer_access.owner, viewer_access.name) = (r.platform, r.host, r.owner, r.name)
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
        on (properties.platform, properties.host, properties.owner, properties.name)
           = (r.platform, r.host, r.owner, r.name)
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
        select newest.repository, newest.attestation_id::text as id, newest.commit_sha as commit,
               newest.overall, newest.received_at
        from repository_current_attestations newest
        where newest.execution_points @> array['check']
          and not exists (
              select 1
              from repository_current_attestations newer
              where newer.repository = newest.repository
                and newer.execution_points @> array['check']
                and (newer.received_at, newer.attestation_id) > (newest.received_at, newest.attestation_id)
          )
    ) latest_check on latest_check.repository = r.repository
    left join lateral (
        select branch, commit_sha as commit, committed_at, observed_at
        from repository_current_heads
        where (platform, host, owner, name) = (r.platform, r.host, r.owner, r.name)
    ) head on true
    left join (
        select newest.repository, newest.outcome, newest.reasons, newest.unmet_since
        from repository_policy_summaries newest
        where newest.applies_from <= statement_timestamp()::date
          and not exists (
              select 1
              from repository_policy_summaries newer
              where newer.repository = newest.repository
                and newer.applies_from > newest.applies_from
                and newer.applies_from <= statement_timestamp()::date
          )
    ) policy on policy.repository = r.repository
    left join (
        select soonest.repository, soonest.applies_from, soonest.outcome, soonest.reasons
        from repository_policy_summaries soonest
        where soonest.applies_from > statement_timestamp()::date
          and not exists (
              select 1
              from repository_policy_summaries sooner
              where sooner.repository = soonest.repository
                and sooner.applies_from < soonest.applies_from
                and sooner.applies_from > statement_timestamp()::date
          )
    ) policy_next on policy_next.repository = r.repository
    left join repository_current_observation_gaps gap
        on (gap.platform, gap.host, gap.owner, gap.name) = (r.platform, r.host, r.owner, r.name)
    -- The status interval in force is the newest one that has begun. The partial index on the
    -- status dimension holds the columns read, so that each repository costs one probe of the index
    -- alone, without a visit to the table.
    left join lateral (
        select i.outcome, i.step, i.valid_from
        from repository_state_intervals i
        where i.repository = r.repository
          and i.dimension = 'status'
          and i.valid_from <= statement_timestamp()
        order by i.valid_from desc, i.id desc
        limit 1
    ) status_interval on true
    left join lateral (
        select version, commit_sha as commit, received_at
        from repository_current_releases
        where repository = r.repository
    ) release on true
    left join (
        select newest.repository, newest.sender as owner, newest.target_name as name, newest.received_at
        from repository_current_deployments newest
        where not exists (
            select 1
            from repository_current_deployments newer
            where newer.repository = newest.repository
              and (newer.received_at, newer.deployment_event_id) > (newest.received_at, newest.deployment_event_id)
        )
    ) deployment on deployment.repository = r.repository
)
-- The columns stay plain: building one JSON document per repository and carrying it through the
-- sort costs more than all lookups together.
select statement_timestamp() as now, overview.*
from overview
order by overview.position
