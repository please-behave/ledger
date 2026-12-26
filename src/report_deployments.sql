-- Requires the CTEs of `report_scope.sql`. The deployment events of the repositories of the scope
-- received within the period, newest first, at most $17 of them, each with the number of all of
-- them, the commit of its release fact when it reports a version, and whether it is still the
-- current deployment of its target and repository.
listed as (
    select e.id, e.sender, e.target_name, e.repository_id, e.version, e.commit_sha, e.auth_method,
           e.received_at, count(*) over () as total
    from deployment_events as e
    where e.repository_id in (select repository_id from scoped)
      and e.received_at >= (select starts from period)
      and e.received_at < (select ends from period)
    order by e.received_at desc, e.id desc
    limit $17
)
select d.id::text as id, jsonb_build_object('owner', d.sender, 'name', d.target_name) as target,
       d.repository_id, s.repository, d.version, d.commit_sha as reported_commit,
       coalesce(d.commit_sha, r.commit_sha) as commit,
       to_char(d.received_at at time zone 'utc', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') as received_at,
       d.received_at::date as day, d.sender, d.auth_method,
       coalesce(c.deployment_event_id = d.id, false) as current, d.total
from listed as d
join scoped as s using (repository_id)
left join release_facts as r on (r.repository_id, r.version) = (d.repository_id, d.version)
left join repository_current_deployments as c
  on (c.repository_id, c.sender, c.target_name) = (d.repository_id, d.sender, d.target_name)
order by d.received_at desc, d.id desc
