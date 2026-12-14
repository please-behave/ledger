repositories as (
    select repository, platform, host, owner, name, archived
    from repository_inventory
    where (not archived or $1) and repository in (select repository from visible)
    -- Sorting the narrow rows here lets the joins and the final sort below handle ordered input.
    order by repository, platform
), overview as (
    select r.repository, r.platform, r.archived, heartbeat.completed_at,
           to_jsonb(latest_check) as latest_check,
           case when head.commit is not null then
               to_jsonb(head) || jsonb_build_object('direct_evidence', coalesce(gap.observed_heads_since_evidence, 0) = 0)
           end as head,
           case when policy.outcome is not null then
               jsonb_build_object('outcome', policy.outcome, 'reasons', policy.reasons)
           end as policy,
           gap.first_uncovered_at, coalesce(gap.observed_heads_since_evidence, 0) as observed_heads_since_evidence,
           to_jsonb(release) as latest_release, to_jsonb(deployment) as latest_deployment,
           coalesce(monitoring.mode, 'full') as monitoring, monitoring.note as monitoring_note,
           monitoring.set_by as monitoring_set_by, monitoring.set_by_name as monitoring_set_by_name,
           monitoring.set_at as monitoring_set_at,
           exists (
               select 1
               from repository_access as access
               join repository_access_users as person using (platform, host, owner, name)
               where (access.platform, access.host, access.owner, access.name) = (r.platform, r.host, r.owner, r.name)
                 and person.user_id = $2
                 and person.administrator
                 and access.read_at >= now() - make_interval(secs => $3)
           ) as viewer_administers,
           exists (
               select 1
               from owner_administrators as administrators
               join owner_administrator_users as person using (platform, host, owner)
               where (administrators.platform, administrators.host, administrators.owner) = (r.platform, r.host, r.owner)
                 and administrators.coverage = 'known'
                 and person.user_id = $2
                 and administrators.read_at >= now() - make_interval(secs => $3)
           ) as viewer_administers_owner
    from repositories r
    left join repository_monitoring monitoring on monitoring.repository = r.repository
    left join lateral (
        select max(completed_at) as completed_at
        from collector_heartbeats
        where platform = r.platform and host = r.host
          and scope in (r.owner || '/*', r.owner || '/' || r.name)
    ) heartbeat on true
    left join lateral (
        select attestation_id as id, commit_sha as commit, overall, received_at
        from repository_current_attestations
        where repository = r.repository and execution_points @> array['check']
        order by received_at desc, attestation_id desc
        limit 1
    ) latest_check on true
    left join lateral (
        select branch, commit_sha as commit, committed_at, observed_at
        from repository_current_heads
        where (platform, host, owner, name) = (r.platform, r.host, r.owner, r.name)
    ) head on true
    left join lateral (
        select outcome, reasons
        from repository_policy_summaries
        where repository = r.repository
          and applies_from <= (statement_timestamp() at time zone 'utc')::date
        order by applies_from desc
        limit 1
    ) policy on true
    left join repository_current_observation_gaps gap
        on (gap.platform, gap.host, gap.owner, gap.name) = (r.platform, r.host, r.owner, r.name)
    left join lateral (
        select version, commit_sha as commit, received_at
        from repository_current_releases
        where repository = r.repository
    ) release on true
    left join lateral (
        select sender as owner, target_name as name, received_at
        from repository_current_deployments
        where repository = r.repository
        order by received_at desc, deployment_event_id desc
        limit 1
    ) deployment on true
)
select clock.now,
       min(overview.completed_at) filter (where not overview.archived) over () as oldest_sync,
       to_jsonb(overview) as facts
from (select statement_timestamp() as now) clock
left join overview on true
order by overview.repository, overview.platform
